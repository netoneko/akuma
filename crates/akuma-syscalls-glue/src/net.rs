use super::*;
#[cfg(feature = "smoltcp")]
use akuma_primitives::{GuardToggle, ToggledGuard};
// Socket types/errnos are only used by the smoltcp socket ops below; the copyin/
// copyout helpers are also used by the Tier-A bounce/socketpair paths and the
// rump-only UnixSocket `sendmsg` variant, so they stay ungated.
#[cfg(feature = "smoltcp")]
use akuma_net::socket::{self, SockAddrIn, libc_errno};

/// Largest bounce buffer a single net syscall will allocate (16 pages).
const NET_BOUNCE_MAX: usize = 64 * 1024;

/// Allocate a zeroed kernel bounce buffer of up to `want` bytes (capped at
/// [`NET_BOUNCE_MAX`]) for a net syscall, **without** risking a whole-kernel
/// abort under memory pressure.
///
/// `alloc::vec![0u8; N]` is an *infallible* allocation: when the kernel heap
/// can't grow — e.g. a process paged in a model larger than RAM and the PMM is
/// down to a fragmented handful of pages — Talc's `handle_oom` returns `Err`
/// and Rust routes through `handle_alloc_error`, which under
/// `panic = "abort"` (every profile) is a bare `brk #1`:
/// EC=0x3c, the whole kernel dies. A 64 KiB buffer needs 16 *physically
/// contiguous* pages — exactly the multi-page heap growth a fragmented pool
/// can't satisfy (single-page growth always can, by the `handle_oom` backoff).
///
/// So allocate *fallibly* (`try_reserve_exact` returns `Err` instead of
/// aborting) and degrade gracefully:
///   1. try the full size — throughput in the common, memory-ample case;
///   2. fall back to a single page (4 KiB needs only one free page, so it's
///      satisfiable whenever any page is free; the syscall returns a short
///      count and the caller loops — always-legal short read/write semantics);
///   3. if even one page can't be had, return `None` → the caller reports
///      ENOMEM instead of taking down the kernel.
///
/// **The length is never more than `want`.** The plan's floor of one byte is a capacity, not a
/// length: callers copy `buf.len()` bytes from the user and send them, or receive `buf.len()`
/// bytes and copy them out. A one-byte buffer for `want == 0` turned `send(fd, p, 0, 0)` into a
/// one-byte send of whatever followed `p` (libslirp sends exactly that after every non-blocking
/// `connect`, so every TCP stream QEMU's user network opened began with a stray byte) and
/// `recv(fd, p, 0, 0)` into a one-byte read written past `p` (`docs/archive/MSG_ERRQUEUE_ATE_DATAGRAMS.md`).
pub fn alloc_net_bounce(want: usize) -> Option<alloc::vec::Vec<u8>> {
    for size in net_bounce_size_plan(want) {
        let mut v = alloc::vec::Vec::<u8>::new();
        if v.try_reserve_exact(size).is_ok() {
            v.resize(size.min(want), 0);
            return Some(v);
        }
    }
    None
}

/// The ordered sizes [`alloc_net_bounce`] attempts, largest first: the full
/// (capped) request, then a single-page fallback that only needs one free
/// page. Pure over its input so the degradation policy is unit-testable
/// without draining real RAM. Both entries are `>= 1` so an empty request
/// still yields a usable (zero-length-after-truncation) buffer rather than a
/// zero-capacity `try_reserve_exact` that the caller can't short-read into.
pub fn net_bounce_size_plan(want: usize) -> [usize; 2] {
    let full = want.clamp(1, NET_BOUNCE_MAX);
    let single_page = 4096usize.min(full);
    [full, single_page]
}

/// The `no-bkl-network` carve-out (Phase 2 of
/// docs/archive/BKL_FINE_GRAINED_LOCKING_PLAN.md), as a [`GuardToggle`] marker —
/// the original of the five, and the template the other four were written from.
///
/// Correctness rests on the state these syscalls mutate already carrying its own
/// fine-grained locks — the per-process fd table (`SharedFdTable`'s spinlocks), the
/// socket descriptor table (`akuma_net::socket::SOCKET_TABLE`), and the network stack
/// (`akuma_net::smoltcp_net::NETWORK`, held under a `PreemptGuard`) — so the BKL is
/// redundant for them; dropping it lets non-network work on other cores proceed in
/// parallel. Blocking waits (`accept`/`connect`/`recv`/DNS) hold none of the inner
/// spinlocks across the wait, so two cores can block in network syscalls at once
/// without wedging (unlike wrapping the whole syscall in one coarse lock).
///
/// **The one with no runtime toggle.** [`enabled`](GuardToggle::enabled) is a
/// constant `true`: this phase shipped before the A/B toggles existed and never grew
/// one, so it is purely compile-time gated. The latching machinery costs it nothing —
/// `COMPILED_IN && true` folds to `COMPILED_IN`.
#[cfg(feature = "smoltcp")]
pub(super) struct NetBkl;

#[cfg(feature = "smoltcp")]
impl GuardToggle for NetBkl {
    const COMPILED_IN: bool = cfg!(kernel_bkl_smp);
    #[inline]
    fn enabled() -> bool {
        true
    }
    #[inline]
    fn enter() {
        akuma_exec::bkl::dropped_window_open();
    }
    #[inline]
    fn exit() {
        akuma_exec::bkl::dropped_window_close();
    }
}

/// RAII guard that runs a native (smoltcp) network syscall **without** the Big
/// Kernel Lock.
///
/// Constructed at the top of each net syscall: `new()` DROPS the BKL so this core
/// runs the syscall concurrently with peer cores, and `drop()` RE-ACQUIRES it on
/// every return path, keeping the syscall wrapper's single `leave_kernel`
/// (`rust_sync_el0_handler` in exceptions.rs) balanced. The pair registers the window
/// in the per-thread ledger so a nested IRQ, page fault, blocking wait, or context
/// switch RESTORES the dropped state on resume instead of silently re-holding the BKL
/// for the window's remainder (the `[BKL] stuck` conversion,
/// docs/archive/BKL_VFS_CARVE_OUT.md §8 — net's blocking recv/accept windows were
/// converted on every wake before the ledger existed).
#[cfg(feature = "smoltcp")]
pub(super) type NetBklGuard = ToggledGuard<NetBkl>;

#[cfg(feature = "smoltcp")]
pub(super) fn sys_socket(domain: i32, sock_type: i32, proto: i32) -> u64 {
    let _net_bkl = NetBklGuard::new();
    use akuma_syscalls_linux::net::sock_flags::{SOCK_CLOEXEC, SOCK_NONBLOCK};
    // Linux's split of `type`: the low four bits are the type, the rest may
    // only be the two flags. A bad family is `EAFNOSUPPORT`; a type this stack
    // does not serve is `EINVAL` — it was `EAFNOSUPPORT` for both until the
    // amd64 kernel's own `socket` arm, which had the Linux split, folded into
    // this one (2026-11-11).
    let base_type = sock_type & 0xf;
    let flags = (sock_type & !0xf).cast_unsigned();
    let cloexec = flags & SOCK_CLOEXEC != 0;
    let nonblock = flags & SOCK_NONBLOCK != 0;
    if flags & !(SOCK_CLOEXEC | SOCK_NONBLOCK) != 0 {
        return EINVAL;
    }
    if domain != 2 {
        akuma_primitives::safe_print!(96, "[syscall] socket(domain={}, type=0x{:x}): unsupported\n", domain, sock_type);
        return EAFNOSUPPORT;
    }
    if base_type != 1 && base_type != 2 && !(base_type == 3 && proto == 1) {
        return EINVAL;
    }
    if proto != 0 && !matches!((base_type, proto), (1, 6) | (2, 17) | (2 | 3, 1)) {
        return neg_errno(libc_errno::EPROTONOSUPPORT);
    }
    let allocated = if proto == 1 { socket::alloc_icmp_socket(base_type == 3) } else { socket::alloc_socket(base_type) };
    if let Some(idx) = allocated {
        let private = akuma_exec::box_registry::is_private_ns(super::caller_box_and_pid().0);
        socket::set_private_loopback(idx, private);
        if let Some(proc) = akuma_exec::process::current_process_shared() {
            let fd = proc.alloc_fd(akuma_exec::process::FileDescriptor::Socket(idx));
            if cloexec {
                proc.set_cloexec(fd);
            }
            if nonblock {
                proc.set_nonblock(fd);
            }
            if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                akuma_primitives::safe_print!(96, "[syscall] socket(type={}) = fd {}\n", if base_type == 2 { "UDP" } else { "TCP" }, fd);
            }
            return u64::from(fd);
        }
        // Process gone between alloc_socket and current_process.
        socket::remove_socket(idx);
        return ESRCH;
    }
    EMFILE
}

/// AF_UNIX `socketpair` (syscall 199).
///
/// Rust std uses this to build the IPC channel that relays a spawned child's
/// exec errno back to the parent. `rustc` calls it before exec'ing the linker,
/// so without it `rustc -C linker=...` fails with ENOSYS ("could not exec the
/// linker: Function not implemented").
///
/// Backed by two unidirectional kernel pipes (px carries endpoint0 -> endpoint1,
/// py carries endpoint1 -> endpoint0). Each endpoint reads from one pipe and
/// writes to the other. NOTE: this approximates SOCK_SEQPACKET with a byte
/// stream — message boundaries are not preserved. That is sufficient for
/// libstd's single fixed-size handshake (and EOF-on-success) but is not a fully
/// conformant SEQPACKET.
pub(super) fn sys_socketpair(domain: i32, sock_type: i32, _proto: i32, sv_ptr: UserAddr) -> u64 {
    let sv_ptr = sv_ptr.get();
    let base_type = sock_type & 0xFF;
    let cloexec = sock_type & 0x80000 != 0;
    let nonblock = sock_type & 0x800 != 0;
    // Only AF_UNIX (1); accept SOCK_STREAM (1) and SOCK_SEQPACKET (5).
    if domain != 1 || (base_type != 1 && base_type != 5) {
        if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
            akuma_primitives::safe_print!(96, "[syscall] socketpair(domain={}, type=0x{:x}): unsupported\n", domain, sock_type);
        }
        return EAFNOSUPPORT;
    }
    if !validate_user_ptr(sv_ptr, 8) {
        return EFAULT;
    }
    let proc = match akuma_exec::process::current_process_shared() {
        Some(p) => p,
        None => return ESRCH,
    };

    // Two unidirectional pipes; each pipe_create() starts at write_count=1,
    // read_count=1, which is exactly one writer + one reader per direction.
    let px = super::pipe::pipe_create();
    let py = super::pipe::pipe_create();

    // Table entries, so the pair carries its socket TYPE and — for
    // SOCK_SEQPACKET — real record boundaries. Without them this syscall's own
    // doc comment was accurate: the pair approximated SEQPACKET with a byte
    // stream and silently merged messages. `None` cannot happen (the type was
    // validated above) but is handled rather than unwrapped, because a panic
    // here would be a kernel abort on a syscall userspace controls.
    let Some((sock0, sock1)) = super::unixsock::socketpair_alloc(sock_type, px, py) else {
        super::pipe::pipe_close_read(px);
        super::pipe::pipe_close_write(px);
        super::pipe::pipe_close_read(py);
        super::pipe::pipe_close_write(py);
        return EAFNOSUPPORT;
    };

    let fd0 = proc.alloc_fd(akuma_exec::process::FileDescriptor::UnixSocket { rx: px, tx: py, sock: sock0 });
    let fd1 = proc.alloc_fd(akuma_exec::process::FileDescriptor::UnixSocket { rx: py, tx: px, sock: sock1 });

    if cloexec {
        proc.set_cloexec(fd0);
        proc.set_cloexec(fd1);
    }
    if nonblock {
        proc.set_nonblock(fd0);
        proc.set_nonblock(fd1);
    }

    let fds = [fd0 as i32, fd1 as i32];
    if write_user_val(sv_ptr, &fds).is_err() {
        // Roll back so we don't leak fds or pipe slots. Closing both directions
        // of each pipe drives its ref counts to zero and destroys it.
        proc.remove_fd(fd0);
        proc.remove_fd(fd1);
        proc.clear_cloexec(fd0);
        proc.clear_cloexec(fd1);
        proc.clear_nonblock(fd0);
        proc.clear_nonblock(fd1);
        super::pipe::pipe_close_read(px);
        super::pipe::pipe_close_write(px);
        super::pipe::pipe_close_read(py);
        super::pipe::pipe_close_write(py);
        super::unixsock::socketpair_rollback(sock0, sock1);
        return EFAULT;
    }
    if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
        akuma_primitives::safe_print!(96, "[syscall] socketpair(AF_UNIX) = ({}, {})\n", fd0, fd1);
    }
    0
}

/// The link-local address every cloud serves instance metadata on, including
/// the instance role's temporary credentials.
#[cfg(feature = "smoltcp")]
const METADATA_IP: [u8; 4] = [169, 254, 169, 254];

/// Destination policy for the shared IPv4 stack.
#[cfg(feature = "smoltcp")]
fn destination_allowed(ip: [u8; 4], private_ns: bool, host_root: bool) -> bool {
    if private_ns && (ip[0] == 127 || ip == [0; 4]) {
        return false;
    }
    ip != METADATA_IP || host_root
}

#[cfg(all(test, feature = "smoltcp"))]
mod destination_tests {
    use super::destination_allowed;

    #[test]
    fn private_namespaces_cannot_address_shared_loopback() {
        for ip in [[127, 0, 0, 1], [127, 255, 255, 254], [0, 0, 0, 0]] {
            assert!(!destination_allowed(ip, true, false));
            assert!(destination_allowed(ip, false, true));
            assert!(destination_allowed(ip, false, false));
        }
        assert!(destination_allowed([10, 0, 2, 2], true, false));
        assert!(!destination_allowed([169, 254, 169, 254], true, false));
        assert!(destination_allowed([169, 254, 169, 254], false, true));
    }
}

#[cfg(feature = "smoltcp")]
fn egress_allowed(idx: usize, ip: [u8; 4]) -> bool {
    let private_ns = socket::with_socket(idx, |sock| sock.private_loopback).unwrap_or(true);
    destination_allowed(ip, private_ns, akuma_exec::process::caller_is_host_root())
}

/// Only host root can bind privileged ports on the shared smoltcp stack.
#[cfg(feature = "smoltcp")]
const UNPRIVILEGED_PORT_START: u16 = 1024;

#[cfg(feature = "smoltcp")]
pub(super) fn sys_bind(fd: u32, addr_ptr: UserAddr, len: usize) -> u64 {
    let addr_ptr = addr_ptr.get();
    let _net_bkl = NetBklGuard::new();
    if len < 16 { return EINVAL; }
    if !validate_user_ptr(addr_ptr, len) { return EFAULT; }
    let mut sa = SockAddrIn::default();
    let copy_len = len.min(core::mem::size_of::<SockAddrIn>());
    if copy_from_user(
        &mut as_user_bytes_mut(core::slice::from_mut(&mut sa))[..copy_len],
        addr_ptr,
    )
    .is_err()
    {
        return EFAULT;
    }
    let addr = sa.to_addr();
    akuma_primitives::safe_print!(96, "[syscall] bind(fd={}, port={}, ip={}.{}.{}.{})\n", fd, addr.port, addr.ip[0], addr.ip[1], addr.ip[2], addr.ip[3]);
    if addr.port != 0
        && addr.port < UNPRIVILEGED_PORT_START
        && !akuma_exec::process::caller_is_host_root()
    {
        return neg_errno(libc_errno::EACCES);
    }
    let idx = match get_socket_from_fd(fd) {
        Some(i) => i,
        None => return not_a_socket(fd),
    };
    match socket::socket_bind(idx, addr) {
        Ok(()) => 0,
        Err(e) => {
            akuma_primitives::safe_print!(64, "[syscall] bind failed: {}\n", e);
            neg_errno(e)
        }
    }
}

#[cfg(feature = "smoltcp")]
pub(super) fn sys_listen(fd: u32, backlog: i32) -> u64 {
    let _net_bkl = NetBklGuard::new();
    let idx = match get_socket_from_fd(fd) {
        Some(i) => i,
        None => return not_a_socket(fd),
    };
    // Linux reads a negative backlog as "as many as allowed" and 0 as one;
    // `socket_listen` clamps the top, and 0 would build no handles at all.
    let backlog = usize::try_from(backlog).map_or(usize::MAX, |b| b.max(1));
    match socket::socket_listen(idx, backlog) {
        Ok(()) => 0,
        Err(e) => neg_errno(e),
    }
}

/// `accept4(2)`; `accept(2)` is this with `flags == 0`.
///
/// Folded in from the amd64 kernel's own arm (2026-11-11), which had three
/// things this one lacked: an unknown flag bit is `EINVAL` before anything is
/// dequeued, `*addrlen` is written, and an `EAGAIN` re-arms the listener's
/// `EPOLLET` edge — tokio's accept loop waits on that edge, and without the
/// re-arm the next connection was never reported to it.
#[cfg(feature = "smoltcp")]
pub(super) fn sys_accept4(fd: u32, addr_ptr: UserAddr, len_ptr: UserAddr, flags: u32) -> u64 {
    let addr_ptr = addr_ptr.get();
    let len_ptr = len_ptr.get();
    use akuma_syscalls_linux::net::sock_flags::{SOCK_CLOEXEC, SOCK_NONBLOCK};
    if flags & !(SOCK_CLOEXEC | SOCK_NONBLOCK) != 0 {
        return EINVAL;
    }
    let _net_bkl = NetBklGuard::new();
    if addr_ptr != 0 && !validate_user_ptr(addr_ptr, 16) { return EFAULT; }
    if len_ptr != 0 && !validate_user_ptr(len_ptr, 4) { return EFAULT; }
    let idx = match get_socket_from_fd(fd) {
        Some(i) => i,
        None => return not_a_socket(fd),
    };
    let nonblock = fd_is_nonblock(fd);
    match socket::socket_accept(idx, nonblock) {
        Ok((new_idx, addr)) => {
            let Some(proc) = akuma_exec::process::current_process_shared() else {
                // Nobody to hand the connection to; leaving it in the table
                // would leak a connection no descriptor can reach.
                socket::remove_socket(new_idx);
                return ESRCH;
            };
            if addr_ptr != 0 {
                let sa = SockAddrIn::from_addr(&addr);
                let _ = write_user_val(addr_ptr, &sa);
                if len_ptr != 0 {
                    let _ = write_user_val(len_ptr, &(core::mem::size_of::<SockAddrIn>() as u32));
                }
            }
            let new_fd = proc.alloc_fd(akuma_exec::process::FileDescriptor::Socket(new_idx));
            if flags & SOCK_CLOEXEC != 0 { proc.set_cloexec(new_fd); }
            if flags & SOCK_NONBLOCK != 0 { proc.set_nonblock(new_fd); }
            u64::from(new_fd)
        }
        Err(e) => {
            if e == libc_errno::EAGAIN {
                super::poll::epoll_on_fd_drained(fd);
            }
            neg_errno(e)
        }
    }
}

#[cfg(feature = "smoltcp")]
pub(super) fn sys_connect(fd: u32, addr_ptr: UserAddr, len: usize) -> u64 {
    let addr_ptr = addr_ptr.get();
    let _net_bkl = NetBklGuard::new();
    if len < 16 { return EINVAL; }
    if !validate_user_ptr(addr_ptr, len) { return EFAULT; }
    let mut sa = SockAddrIn::default();
    let copy_len = len.min(core::mem::size_of::<SockAddrIn>());
    if copy_from_user(
        &mut as_user_bytes_mut(core::slice::from_mut(&mut sa))[..copy_len],
        addr_ptr,
    )
    .is_err()
    {
        return EFAULT;
    }
    let addr = sa.to_addr();
    let idx = match get_socket_from_fd(fd) {
        Some(i) => i,
        None => return not_a_socket(fd),
    };
    if !egress_allowed(idx, addr.ip) {
        return neg_errno(libc_errno::EACCES);
    }
    if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
        akuma_primitives::safe_print!(96, "[syscall] connect(fd={}, ip={}.{}.{}.{}:{})\n", fd, addr.ip[0], addr.ip[1], addr.ip[2], addr.ip[3], addr.port);
    }
    let nonblock = fd_is_nonblock(fd);
    match socket::socket_connect(idx, addr, nonblock) {
        Ok(()) => {
            if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                akuma_primitives::safe_print!(64, "[syscall] connect(fd={}) = OK\n", fd);
            }
            0
        }
        Err(e) if e == libc_errno::EINPROGRESS => {
            if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                akuma_primitives::safe_print!(64, "[syscall] connect(fd={}) = EINPROGRESS\n", fd);
            }
            EINPROGRESS
        }
        Err(e) => {
            if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                akuma_primitives::safe_print!(64, "[syscall] connect(fd={}) = err {}\n", fd, e);
            }
            neg_errno(e)
        }
    }
}

#[cfg(feature = "smoltcp")]
pub(super) fn sys_getsockname(fd: u32, addr_ptr: UserAddr, len_ptr: UserAddr) -> u64 {
    let addr_ptr = addr_ptr.get();
    let len_ptr = len_ptr.get();
    let _net_bkl = NetBklGuard::new();
    if addr_ptr == 0 || len_ptr == 0 { return EINVAL; }
    if !validate_user_ptr(len_ptr, 4) { return EFAULT; }
    let idx = match get_socket_from_fd(fd) {
        Some(i) => i,
        None => return not_a_socket(fd),
    };
    let (port, bound_ip) = socket::with_socket(idx, |s| (s.bind_port.unwrap_or(0), s.bind_ip))
        .unwrap_or((0, socket::INADDR_ANY));
    // A socket bound to a specific address reports that address. An unbound or
    // wildcard one keeps reporting the NIC's, which is what this always did
    // (Linux would say 0.0.0.0 for a wildcard listener).
    let local_ip = if bound_ip == socket::INADDR_ANY {
        akuma_net::smoltcp_net::get_local_ip()
    } else {
        bound_ip
    };
    let sa = SockAddrIn {
        sin_family: 2,
        sin_port: port.to_be(),
        sin_addr: u32::from_ne_bytes(local_ip),
        sin_zero: [0u8; 8],
    };
    if validate_user_ptr(addr_ptr, core::mem::size_of::<SockAddrIn>()) {
        if write_user_val(addr_ptr, &sa).is_err() {
            return EFAULT;
        }
        let out_len = core::mem::size_of::<SockAddrIn>() as u32;
        if write_user_val(len_ptr, &out_len).is_err() {
            return EFAULT;
        }
    }
    0
}

#[cfg(feature = "smoltcp")]
pub(super) fn sys_getpeername(fd: u32, addr_ptr: UserAddr, len_ptr: UserAddr) -> u64 {
    let addr_ptr = addr_ptr.get();
    let len_ptr = len_ptr.get();
    let _net_bkl = NetBklGuard::new();
    if addr_ptr == 0 || len_ptr == 0 { return EINVAL; }
    if !validate_user_ptr(len_ptr, 4) { return EFAULT; }
    let idx = match get_socket_from_fd(fd) {
        Some(i) => i,
        None => return not_a_socket(fd),
    };

    let remote = socket::with_socket(idx, |sock| {
        match &sock.inner {
            socket::SocketType::Stream(h) => {
                akuma_net::smoltcp_net::with_network(|net| {
                    let s = net.sockets.get::<smoltcp::socket::tcp::Socket>(*h);
                    s.remote_endpoint().map(|ep| {
                        let ip = match ep.addr {
                            smoltcp::wire::IpAddress::Ipv4(addr) => addr.octets(),
                        };
                        (ip, ep.port)
                    })
                }).flatten()
            }
            socket::SocketType::Datagram { peer, .. } | socket::SocketType::Icmp { peer, .. } => {
                peer.map(|p| (p.ip, p.port))
            }
            _ => None,
        }
    }).flatten();

    match remote {
        Some((ip, port)) => {
            let sa = SockAddrIn {
                sin_family: 2,
                sin_port: port.to_be(),
                sin_addr: u32::from_ne_bytes(ip),
                sin_zero: [0u8; 8],
            };
            if validate_user_ptr(addr_ptr, core::mem::size_of::<SockAddrIn>()) {
                if write_user_val(addr_ptr, &sa).is_err() {
                    return EFAULT;
                }
                let out_len = core::mem::size_of::<SockAddrIn>() as u32;
                if write_user_val(len_ptr, &out_len).is_err() {
                    return EFAULT;
                }
            }
            0
        }
        None => neg_errno(libc_errno::ENOTCONN),
    }
}

/// `MSG_DONTWAIT` — a per-call non-blocking request, independent of the fd's
/// `O_NONBLOCK`.
///
/// Every AF_UNIX path took its `flags` as `_flags` before this, so a caller that
/// used `MSG_DONTWAIT` instead of setting `O_NONBLOCK` got a **blocking** call.
/// That is the one ignored flag whose failure mode is a hang rather than a wrong
/// answer, which is why it is honoured first.
pub(super) const MSG_DONTWAIT: i32 = 0x40;
/// `MSG_PEEK` — read without consuming.
pub(super) const MSG_PEEK: i32 = 0x02;
/// `MSG_TRUNC` — set in `recvmsg`'s reply when a record was truncated.
pub(super) const MSG_TRUNC: i32 = 0x20;
/// `MSG_ERRQUEUE` — read the socket's error queue (`IP_RECVERR`'s ICMP reports), not its data.
///
/// Nothing here keeps an error queue, so the queue is always empty and the answer is `EAGAIN`, as
/// Linux gives for an empty one whether or not the socket blocks. Ignoring the flag handed the
/// caller the next *datagram* as if it were an error report: libslirp (QEMU's user network) asks
/// for the error queue before every `recvfrom`, so each DNS answer it forwarded was consumed and
/// dropped (`docs/archive/MSG_ERRQUEUE_ATE_DATAGRAMS.md`).
#[cfg(feature = "smoltcp")]
pub(super) const MSG_ERRQUEUE: i32 = 0x2000;

/// Copy `len` bytes in from userspace and send them on a unix socket.
///
/// Shared by `sendto` and `sendmsg` so the framing decision happens in exactly
/// one place. The bounce is fallible ([`alloc_net_bounce`]) for the same reason
/// every other net path's is: an infallible `vec![0; N]` on a fragmented heap is
/// a whole-kernel abort, not an error return.
///
/// `dest_addr`/`addr_len` carry `sendto`'s destination. They matter only for
/// `SOCK_DGRAM`, which has no peer to write through — and passing 0 for them is
/// **not** the same as passing an unnamed address: the first means "no
/// destination given" (fine on a connected socket), the second is a malformed
/// one. `read_dest` keeps them apart.
fn unix_send_user(fd: u32, buf_ptr: UserAddr, len: usize, flags: i32, dest_addr: u64, addr_len: usize) -> SysResult {
    let buf_ptr = buf_ptr.get();
    let dest = super::unixsock::read_dest(UserAddr::new(dest_addr), addr_len)?;
    let dontwait = flags & MSG_DONTWAIT != 0;
    if len == 0 {
        return Ok(super::unixsock::unix_sendto(fd, &[], dest.as_ref(), dontwait));
    }
    if !validate_user_ptr(buf_ptr, len) {
        return Err(Errno::EFAULT);
    }
    let mut kbuf = match alloc_net_bounce(len) {
        Some(b) => b,
        None => return Err(Errno::ENOMEM),
    };
    if copy_from_user(&mut kbuf, buf_ptr).is_err() {
        return Err(Errno::EFAULT);
    }
    Ok(super::unixsock::unix_sendto(fd, &kbuf, dest.as_ref(), dontwait))
}

/// Receive from a unix socket into a user buffer. Returns `(ret, truncated)`.
fn unix_recv_user(fd: u32, buf_ptr: UserAddr, len: usize, flags: i32) -> (u64, bool) {
    let buf_ptr = buf_ptr.get();
    if len == 0 {
        return (0, false);
    }
    if !validate_user_ptr(buf_ptr, len) {
        return (EFAULT, false);
    }
    let mut kbuf = match alloc_net_bounce(len) {
        Some(b) => b,
        None => return (ENOMEM, false),
    };
    let (ret, truncated) = super::unixsock::unix_recv(
        fd,
        &mut kbuf,
        flags & MSG_DONTWAIT != 0,
        flags & MSG_PEEK != 0,
    );
    if (ret as i64) > 0 {
        let n = ret as usize;
        if copy_to_user(buf_ptr, &kbuf[..n.min(kbuf.len())]).is_err() {
            return (EFAULT, false);
        }
    }
    (ret, truncated)
}

#[cfg(feature = "smoltcp")]
pub(super) fn sys_sendto(fd: u32, buf_ptr: UserAddr, len: usize, _flags: i32, dest_addr: u64, addr_len: usize) -> u64 {
    let buf_ptr = buf_ptr.get();
    // AF_UNIX socketpair endpoint: send == write to the tx pipe. Checked BEFORE
    // dropping the BKL: the pipe/fs paths take spinlocks that BKL-holding peers
    // also take, which must not happen in the BKL-free window (AB-BA with a
    // nested IRQ's enter_kernel — see NetBklGuard).
    if fd_is_unix_socket(fd) {
        return flat(unix_send_user(fd, UserAddr::new(buf_ptr), len, _flags, dest_addr, addr_len));
    }
    #[cfg(feature = "sc-private-ns")]
    if let Some(r) = super::netlink::send(fd, UserAddr::new(buf_ptr), len) {
        return r;
    }
    let _net_bkl = NetBklGuard::new();
    if !validate_user_ptr(buf_ptr, len) { return EFAULT; }
    let mut kernel_buf = match alloc_net_bounce(len) {
        Some(b) => b,
        None => return ENOMEM,
    };
    let chunk_len = kernel_buf.len();
    if copy_from_user(&mut kernel_buf, buf_ptr).is_err() {
        return EFAULT;
    }
    let buf = &kernel_buf[..chunk_len];
    
    let idx = match get_socket_from_fd(fd) {
        Some(i) => i,
        None => return not_a_socket(fd),
    };

    if socket::is_message_socket(idx) {
        let dest = if dest_addr != 0 && addr_len >= 16 {
            if !validate_user_ptr(dest_addr, addr_len) { return EFAULT; }
            let mut sa = SockAddrIn::default();
            let sa_copy_len = addr_len.min(core::mem::size_of::<SockAddrIn>());
            if copy_from_user(
                &mut as_user_bytes_mut(core::slice::from_mut(&mut sa))[..sa_copy_len],
                dest_addr,
            )
            .is_err()
            {
                return EFAULT;
            }
            let a = sa.to_addr();
            if !egress_allowed(idx, a.ip) {
                return neg_errno(libc_errno::EACCES);
            }
            // Gated like the DNS trace directly below it — this fires on EVERY
            // sendto, i.e. per datagram on the UDP send path. Same class as the
            // ungated `epoll_ctl` trace in poll.rs (LONG_ROAD_TO_REDIS_PART_2.md §9).
            if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                akuma_primitives::safe_print!(96, "[syscall] sendto(fd={}, len={}, dest={}.{}.{}.{}:{})\n", fd, len, a.ip[0], a.ip[1], a.ip[2], a.ip[3], a.port);
            }
            // Extra debug for DNS traffic
            if akuma_config::SYSCALL_DEBUG_NET_ENABLED && a.port == 53 {
                akuma_primitives::tprint!(128, "[DNS] query sent: fd={} len={} to {}.{}.{}.{}:53\n", 
                    fd, len, a.ip[0], a.ip[1], a.ip[2], a.ip[3]);
            }
            a
        } else {
            match socket::udp_default_peer(idx) {
                Some(peer) => peer,
                None => return neg_errno(libc_errno::EDESTADDRREQ),
            }
        };
        match socket::socket_send_udp(idx, buf, dest) {
            Ok(n) => {
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED && dest.port == 53 {
                    akuma_primitives::tprint!(64, "[DNS] query sent OK: {} bytes\n", n);
                }
                n as u64
            }
            Err(e) => {
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED && dest.port == 53 {
                    akuma_primitives::tprint!(64, "[DNS] query send error: {}\n", e);
                }
                neg_errno(e)
            }
        }
    } else {
        match socket::socket_send(idx, buf, fd_is_nonblock(fd)) {
            Ok(n) => {
                // A short write means the transmit buffer filled. Re-arm the
                // EPOLLET edge so the drain that follows counts as a fresh
                // EPOLLOUT — see `epoll_on_fd_write_blocked`.
                if n < buf.len() {
                    super::poll::epoll_on_fd_write_blocked(fd);
                }
                n as u64
            }
            Err(e) => {
                if e == libc_errno::EAGAIN {
                    super::poll::epoll_on_fd_write_blocked(fd);
                }
                neg_errno(e)
            }
        }
    }
}

#[cfg(feature = "smoltcp")]
pub(super) fn sys_recvfrom(fd: u32, buf_ptr: UserAddr, len: usize, _flags: i32, src_addr: u64, addr_len_ptr: UserAddr) -> u64 {
    let buf_ptr = buf_ptr.get();
    let addr_len_ptr = addr_len_ptr.get();
    // AF_UNIX socketpair endpoint: recv == read from the rx pipe. Checked BEFORE
    // dropping the BKL — see sys_sendto.
    if fd_is_unix_socket(fd) {
        return unix_recv_user(fd, UserAddr::new(buf_ptr), len, _flags).0;
    }
    #[cfg(feature = "sc-private-ns")]
    if let Some(r) = super::netlink::recv(fd, UserAddr::new(buf_ptr), len) {
        return r;
    }
    let _net_bkl = NetBklGuard::new();
    if !validate_user_ptr(buf_ptr, len) { return EFAULT; }
    let mut kernel_buf = match alloc_net_bounce(len) {
        Some(b) => b,
        None => return ENOMEM,
    };
    let idx = match get_socket_from_fd(fd) {
        Some(i) => i,
        None => return not_a_socket(fd),
    };
    if _flags & MSG_ERRQUEUE != 0 {
        return neg_errno(libc_errno::EAGAIN);
    }
    let nonblock = fd_is_nonblock(fd) || (socket::is_icmp_socket(idx) && _flags & 0x40 != 0);

    if socket::is_message_socket(idx) {
        if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
            akuma_primitives::tprint!(96, "[UDP] recvfrom: fd={} len={} nonblock={}\n", fd, len, nonblock);
        }
        match recv_message(idx, &mut kernel_buf, nonblock) {
            Ok((n, from)) => {
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                    let ip = from.ip;
                    akuma_primitives::tprint!(96, "[UDP] recvfrom OK: {} bytes from {}.{}.{}.{}:{}\n", 
                        n, ip[0], ip[1], ip[2], ip[3], from.port);
                }
                if copy_to_user(buf_ptr, &kernel_buf[..n]).is_err() {
                    return EFAULT;
                }
                if src_addr != 0 && addr_len_ptr != 0
                    && validate_user_ptr(src_addr, core::mem::size_of::<SockAddrIn>())
                        && validate_user_ptr(addr_len_ptr, core::mem::size_of::<u32>())
                    {
                        let sa = SockAddrIn::from_addr(&from);
                        let _ = write_user_val(src_addr, &sa);
                        let out_len = core::mem::size_of::<SockAddrIn>() as u32;
                        let _ = write_user_val(addr_len_ptr, &out_len);
                    }
                n as u64
            }
            Err(e) => {
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED && e != libc_errno::EAGAIN {
                    akuma_primitives::tprint!(64, "[UDP] recvfrom error: {}\n", e);
                }
                neg_errno(e)
            }
        }
    } else {
        match socket::socket_recv(idx, &mut kernel_buf, nonblock) {
            Ok(n) => {
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                    akuma_primitives::tprint!(96, "[TCP] recvfrom fd={} got={}\n", fd, n);
                }
                if copy_to_user(buf_ptr, &kernel_buf[..n]).is_err() {
                    return EFAULT;
                }
                // Reset the EPOLLET edge so the next data arrival fires EPOLLIN.
                // BoringSSL/bun reads one TLS record at a time without draining to EAGAIN,
                // so we can't rely on EAGAIN to reset the edge.
                super::poll::epoll_on_fd_drained(fd);
                n as u64
            }
            Err(e) => {
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                    akuma_primitives::tprint!(64, "[TCP] recvfrom fd={} err={}\n", fd, e);
                }
                if e == libc_errno::EAGAIN {
                    super::poll::epoll_on_fd_drained(fd);
                }
                neg_errno(e)
            }
        }
    }
}

// Rump-only build (no smoltcp): the native socket table is gone, but a UnixSocket
// (pipe-backed) fd still needs send/recv, which map to pipe write/read. This is
// how the box-0 `rump_server`'s fd-3 sysproxy channel works: rump_server is
// excluded from box interception, so its `send()`/`recv()` on fd 3 fall through to
// here — the sysproxy banner + reply frames flow through this path. Without it the
// handshake banner send fails and box 0's rump stack never comes up. A real AF_INET
// socket cannot exist without smoltcp, so anything else is EBADF.
#[cfg(not(feature = "smoltcp"))]
pub(super) fn sys_sendto(fd: u32, buf_ptr: UserAddr, len: usize, _flags: i32, _dest_addr: u64, _addr_len: usize) -> u64 {
    if fd_is_unix_socket(fd) {
        return flat(unix_send_user(fd, buf_ptr, len, _flags, _dest_addr, _addr_len));
    }
    #[cfg(feature = "sc-private-ns")]
    if let Some(r) = super::netlink::send(fd, buf_ptr, len) {
        return r;
    }
    EBADF
}

#[cfg(not(feature = "smoltcp"))]
pub(super) fn sys_recvfrom(fd: u32, buf_ptr: UserAddr, len: usize, _flags: i32, _src_addr: u64, _addr_len_ptr: UserAddr) -> u64 {
    if fd_is_unix_socket(fd) {
        return unix_recv_user(fd, buf_ptr, len, _flags).0;
    }
    #[cfg(feature = "sc-private-ns")]
    if let Some(r) = super::netlink::recv(fd, buf_ptr, len) {
        return r;
    }
    EBADF
}

/// `shutdown(fd, how)` — half-close a TCP connection, keeping the fd.
///
/// A `return 0` stub until 2026-08-20, which made `SHUT_WR` a lie: no FIN ever
/// reached the peer. See [`akuma_net::socket::socket_shutdown`] for what that
/// cost (5 s per nginx request). Non-socket fds keep the old permissive
/// success — nothing in the tree half-closes a pipe, and failing them now would
/// be a new error where there has never been one.
#[cfg(feature = "smoltcp")]
pub(super) fn sys_shutdown(fd: u32, how: i32) -> u64 {
    let Some(idx) = get_socket_from_fd(fd) else { return 0 };
    match socket::socket_shutdown(idx, how) {
        Ok(()) => 0,
        Err(e) => neg_errno(e),
    }
}

#[cfg(not(feature = "smoltcp"))]
pub(super) fn sys_shutdown(_fd: u32, _how: i32) -> u64 { 0 }

/// Read a `struct timeval` option value and convert it to microseconds.
///
/// Returns `Ok(None)` for an all-zero timeval, because POSIX says zero means
/// "no timeout, block indefinitely" — NOT "time out immediately". Returns
/// `Err(())` for a malformed or unreadable value, which the caller reports as
/// `EINVAL`. The two nested "nothing"s mean different things, hence the
/// `Result` rather than an `Option<Option<_>>`.
#[cfg(feature = "smoltcp")]
#[allow(clippy::result_unit_err)]
fn read_timeval_us(optval: u64, optlen: u32) -> Result<Option<u64>, ()> {
    if optval == 0 || (optlen as usize) < core::mem::size_of::<Timeval>() {
        return Err(());
    }
    let mut tv = Timeval::default();
    if read_user_into(&mut tv, optval).is_err() {
        return Err(());
    }
    if tv.tv_sec < 0 || tv.tv_usec < 0 {
        return Err(());
    }
    let us = tv.to_us();
    Ok(if us == 0 { None } else { Some(us) })
}

#[cfg(feature = "smoltcp")]
pub(super) fn sys_setsockopt(fd: u32, level: i32, optname: i32, optval: u64, optlen: u32) -> u64 {
    let _net_bkl = NetBklGuard::new();
    const SOL_SOCKET: i32 = 1;
    const IPPROTO_TCP: i32 = 6;
    const SO_REUSEADDR: i32 = 2;
    const SO_KEEPALIVE: i32 = 9;
    const SO_RCVBUF: i32 = 8;
    const SO_SNDBUF: i32 = 7;
    const SO_LINGER: i32 = 13;
    const SO_REUSEPORT: i32 = 15;
    const SO_RCVTIMEO: i32 = 20;
    const SO_SNDTIMEO: i32 = 21;
    const TCP_NODELAY: i32 = 1;
    const TCP_CORK: i32 = 3;
    const TCP_KEEPIDLE: i32 = 4;
    const TCP_KEEPINTVL: i32 = 5;
    const TCP_KEEPCNT: i32 = 6;

    // Read the value if provided
    let mut val: i32 = 0;
    if optval != 0 && optlen >= 4 && read_user_into(&mut val, optval).is_err() {
        return EFAULT;
    }

    let idx = match get_socket_from_fd(fd) {
        Some(i) => i,
        None => return not_a_socket(fd),
    };

    if level == 0 && socket::is_icmp_socket(idx) {
        if optlen < 4 || optval == 0 { return EINVAL; }
        return match akuma_net::icmp::set_option(idx, optname, val) { Ok(()) => 0, Err(e) => neg_errno(e) };
    }
    if level == SOL_SOCKET && socket::is_icmp_socket(idx) && optname == 29 {
        return neg_errno(libc_errno::ENOPROTOOPT); // SO_TIMESTAMP ancillary data is unsupported.
    }
    match level {
        SOL_SOCKET => {
            match optname {
                SO_REUSEADDR | SO_REUSEPORT => {
                    // We always allow address reuse - nothing to do
                    0
                }
                SO_KEEPALIVE => {
                    // Arms smoltcp's keep-alive timer, not just a bool — see
                    // `socket::set_socket_keepalive`.
                    socket::set_socket_keepalive(idx, val != 0);
                    0
                }
                SO_RCVBUF | SO_SNDBUF => {
                    if let Ok(asked) = usize::try_from(val) {
                        socket::set_socket_buffer(idx, optname == SO_RCVBUF, asked);
                    }
                    0
                }
                SO_LINGER => {
                    0
                }
                // Both used to fall through to the `_` arm below: accepted,
                // logged, and dropped. A client could not tell, because
                // `getsockopt` had no arm for them either — so a read that the
                // caller believed was bounded to 2 s was not bounded at all
                // (and then died at the kernel's own hidden 30 s cap).
                SO_RCVTIMEO | SO_SNDTIMEO => {
                    match read_timeval_us(optval, optlen) {
                        Ok(us) => {
                            socket::set_socket_timeout(idx, optname == SO_RCVTIMEO, us);
                            0
                        }
                        Err(()) => EINVAL,
                    }
                }
                _ => {
                    if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                        akuma_primitives::tprint!(128, "[setsockopt] SOL_SOCKET optname={} ignored\n", optname);
                    }
                    0
                }
            }
        }
        IPPROTO_TCP => {
            match optname {
                TCP_NODELAY => {
                    // We already disable Nagle by default, but track the setting
                    socket::set_tcp_nodelay(idx, val != 0);
                    0
                }
                TCP_CORK => {
                    0
                }
                TCP_KEEPIDLE | TCP_KEEPINTVL | TCP_KEEPCNT => {
                    0
                }
                _ => {
                    if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                        akuma_primitives::tprint!(128, "[setsockopt] IPPROTO_TCP optname={} ignored\n", optname);
                    }
                    0
                }
            }
        }
        _ => {
            if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                akuma_primitives::tprint!(128, "[setsockopt] level={} optname={} ignored\n", level, optname);
            }
            0
        }
    }
}

#[cfg(feature = "smoltcp")]
pub(super) fn sys_getsockopt(fd: u32, level: i32, optname: i32, optval: u64, optlen: u64) -> u64 {
    let _net_bkl = NetBklGuard::new();
    const SOL_SOCKET: i32 = 1;
    const SO_ERROR: i32 = 4;
    const SO_SNDBUF: i32 = 7;
    const SO_RCVBUF: i32 = 8;
    const SO_KEEPALIVE: i32 = 9;
    const SO_TYPE: i32 = 3;
    const SO_RCVTIMEO: i32 = 20;
    const SO_SNDTIMEO: i32 = 21;
    const SO_PEERCRED: i32 = 17;

    if optval == 0 || optlen == 0 { return 0; }
    let mut len: u32 = 0;
    if read_user_into(&mut len, optlen).is_err() {
        return EFAULT;
    }

    // AF_UNIX owns `SO_PEERCRED` (a 12-byte `struct ucred`, not the 4-byte int
    // the common path below assumes) and `SO_TYPE` (which that path hardcoded to
    // 1/SOCK_STREAM for every non-AF_INET fd, so a SEQPACKET or DGRAM socket
    // misreported itself). Shared with the rump-only dispatch — see
    // `unix_getsockopt`.
    if let Some(r) = unix_getsockopt(fd, level, optname, optval, optlen) {
        return r;
    }
    // `SO_PEERCRED` on a non-unix fd: there is no peer credential on a TCP
    // socket, and Linux reports ENOPROTOOPT; `EOPNOTSUPP` is the nearest name
    // this errno table has.
    if level == SOL_SOCKET && optname == SO_PEERCRED {
        return neg_errno(libc_errno::EOPNOTSUPP);
    }

    // `IP_OPTIONS`: this stack never sets any, and Linux reports that as a
    // **length of 0**. The common path below answers every option it does not
    // know with a 4-byte zero, which for this one means "four bytes of IP
    // options" — and OpenSSH's `check_ip_options` takes any non-zero length as
    // source routing, logs `Connection from … with IP opts: 00 00 00 00` and
    // closes the connection with exit 255, before sending a banner
    // (`docs/archive/AKUMA_GENTOO.md`, 2026-10-15).
    const IPPROTO_IP: i32 = 0;
    const IP_OPTIONS: i32 = 4;
    if level == IPPROTO_IP && optname == IP_OPTIONS {
        let out_len: u32 = 0;
        if write_user_val(optlen, &out_len).is_err() {
            return EFAULT;
        }
        return 0;
    }

    // These two answer with a 16-byte `struct timeval`, not the 4-byte int
    // every other option here uses, so they are handled before the common
    // path. Without a readback a client cannot distinguish "honoured" from
    // "accepted and dropped" — which is how the missing SO_RCVTIMEO
    // implementation went unnoticed. Rust's `TcpStream::read_timeout()` is
    // exactly this call.
    if level == SOL_SOCKET && (optname == SO_RCVTIMEO || optname == SO_SNDTIMEO) {
        let tv_size = core::mem::size_of::<Timeval>();
        if (len as usize) < tv_size || !validate_user_ptr(optval, tv_size) {
            return EFAULT;
        }
        let us = get_socket_from_fd(fd)
            .and_then(|idx| socket::socket_timeout(idx, optname == SO_RCVTIMEO));
        // No timeout is reported as an all-zero timeval, matching how POSIX
        // spells "block indefinitely" on the way in.
        let tv = us.map_or_else(Timeval::default, |us| Timeval {
            tv_sec: (us / 1_000_000) as i64,
            tv_usec: (us % 1_000_000) as i64,
        });
        if write_user_val(optval, &tv).is_err() {
            return EFAULT;
        }
        let out_len = tv_size as u32;
        if write_user_val(optlen, &out_len).is_err() {
            return EFAULT;
        }
        return 0;
    }

    // `SO_PEERPIDFD` names an fd, so the default arm's "0" below would hand the
    // caller fd 0 to own and close. Only AF_UNIX (above) has a peer process.
    if level == SOL_SOCKET && optname == 77 {
        return ENODATA;
    }

    if (len as usize) < 4 || !validate_user_ptr(optval, 4) { return EFAULT; }

    let val: i32 = if level == SOL_SOCKET {
        match optname {
            SO_ERROR => {
                match get_socket_from_fd(fd) {
                    // A connect the kernel abandoned at `CONNECT_TIMEOUT_US`
                    // reports ETIMEDOUT, not the ECONNREFUSED that reading the
                    // bare `Closed` state below would produce. Checked first
                    // because it is the more specific answer for the same state.
                    Some(idx) if akuma_net::socket::take_connect_timed_out(idx) => {
                        libc_errno::ETIMEDOUT
                    }
                    Some(idx) => socket::with_socket(idx, |sock| {
                        if let socket::SocketType::Stream(h) = &sock.inner {
                            akuma_net::smoltcp_net::with_network(|net| {
                                let s = net.sockets.get::<smoltcp::socket::tcp::Socket>(*h);
                                if s.is_active() || s.may_send() { 0 }
                                else { libc_errno::ECONNREFUSED }
                            }).unwrap_or(0)
                        } else {
                            0
                        }
                    }).unwrap_or(0),
                    None => 0,
                }
            }
            SO_TYPE => {
                if let Some(idx) = get_socket_from_fd(fd) {
                    if socket::with_socket(idx, |s| matches!(s.inner, socket::SocketType::Icmp { raw: true, .. })).unwrap_or(false) { 3 } else if socket::is_message_socket(idx) { 2 } else { 1 }
                } else {
                    1
                }
            }
            SO_SNDBUF | SO_RCVBUF => get_socket_from_fd(fd).and_then(socket::socket_buffers).map_or(131_072, |(rx, tx)| {
                i32::try_from(if optname == SO_RCVBUF { rx } else { tx }).unwrap_or(i32::MAX)
            }),
            SO_KEEPALIVE => 0,
            _ => 0,
        }
    } else {
        0
    };

    // `SO_ERROR` is what a non-blocking connect's outcome is read through, so
    // its value and the socket state behind it are the two things any connect
    // investigation needs side by side.
    if akuma_config::SYSCALL_DEBUG_NET_ENABLED && level == SOL_SOCKET && optname == SO_ERROR {
        let st = get_socket_from_fd(fd).map_or("no-fd", socket_tcp_state_str);
        akuma_primitives::tprint!(96, "[soerr] fd={} val={} state={}\n", fd, val, st);
    }

    if write_user_val(optval, &val).is_err() {
        return EFAULT;
    }
    let out_len: u32 = 4;
    if write_user_val(optlen, &out_len).is_err() {
        return EFAULT;
    }
    0
}

/// Gather every iovec of a `msghdr` into one kernel buffer.
///
/// **This is the fix for a silent data loss.** The AF_UNIX arm of the smoltcp
/// `sendmsg` used `iovs[0]` only and returned its length, so a caller passing a
/// header+payload iovec pair lost the payload and got a short count it had no
/// reason to distrust. The rump-only arm of the *same syscall* coalesced all
/// iovecs correctly, so the two arms disagreed. Nothing in a kernel log shows
/// this; the caller simply sends less than it asked to.
///
/// Coalescing into ONE buffer is also required, not merely tidy: for a framed
/// socket the whole message must reach the pipe in a single write or the record
/// boundary would land mid-message, and on the rump sysproxy channel one write
/// is one wake with one complete frame (docs/archive/RUMP_SYSPROXY_LATENCY_FIX.md
/// §3q).
///
/// Returns `Err(errno)` on a bad pointer or an unsatisfiable allocation.
// Every caller is `#[cfg(feature = "smoltcp")]`, so this carries the same gate.
// It was ungated while this file lived in the binary and the workspace's
// `dead_code = "deny"` did not catch it; as a crate it does.
#[cfg(feature = "smoltcp")]
fn gather_iovecs(iovs: &[super::fs::IoVec]) -> Result<alloc::vec::Vec<u8>, Errno> {
    let total = iovs.iter().fold(0usize, |a, v| a.saturating_add(v.iov_len));
    if total == 0 {
        return Ok(alloc::vec::Vec::new());
    }
    let mut buf = match alloc_net_bounce(total) {
        Some(b) => b,
        None => return Err(Errno::ENOMEM),
    };
    // `alloc_net_bounce` may hand back a single page instead of the full size
    // under memory pressure; copy only as much as it actually gave us and let
    // the caller report the short count, exactly as write(2) permits.
    let cap = buf.len();
    let mut off = 0usize;
    for iov in iovs {
        if off >= cap {
            break;
        }
        if iov.iov_len == 0 {
            continue;
        }
        if !validate_user_ptr(iov.iov_base, iov.iov_len) {
            return Err(Errno::EFAULT);
        }
        let n = iov.iov_len.min(cap - off);
        if copy_from_user(&mut buf[off..off + n], iov.iov_base).is_err() {
            return Err(Errno::EFAULT);
        }
        off += n;
    }
    buf.truncate(off);
    Ok(buf)
}

/// Scatter a received buffer back across a `msghdr`'s iovecs.
///
/// The mirror of [`gather_iovecs`], and missing for the same reason: `recvmsg`
/// filled `iovs[0]` only, so a caller that split a fixed header from a payload
/// buffer — the normal way to read a framed protocol — got the header and
/// nothing else.
fn scatter_iovecs(iovs: &[super::fs::IoVec], data: &[u8]) -> Result<usize, Errno> {
    let mut off = 0usize;
    for iov in iovs {
        if off >= data.len() {
            break;
        }
        if iov.iov_len == 0 {
            continue;
        }
        if !validate_user_ptr(iov.iov_base, iov.iov_len) {
            return Err(Errno::EFAULT);
        }
        let n = iov.iov_len.min(data.len() - off);
        if copy_to_user(iov.iov_base, &data[off..off + n]).is_err() {
            return Err(Errno::EFAULT);
        }
        off += n;
    }
    Ok(off)
}

/// The AF_UNIX answers to `getsockopt`, reachable on **every** build.
///
/// Returns `None` for an option this does not own, so the caller falls through
/// to the native stack's handling (or to `ENETDOWN` where there is none).
///
/// Split out of the `smoltcp`-gated `sys_getsockopt` because a rump-only build
/// has no such function, and routing `GETSOCKOPT` to `net_enetdown()` there made
/// `SO_PEERCRED` on a perfectly good unix socket answer **ENETDOWN** — a network
/// error for a socket that has no network. Found by running the probe on the
/// rump devbox.
pub(super) fn unix_getsockopt(fd: u32, level: i32, optname: i32, optval: u64, optlen: u64) -> Option<u64> {
    const SOL_SOCKET: i32 = 1;
    const SO_TYPE: i32 = 3;
    const SO_PEERCRED: i32 = 17;
    const SO_PEERPIDFD: i32 = 77;
    if level != SOL_SOCKET {
        return None;
    }
    if optval == 0 || optlen == 0 {
        return None;
    }
    let mut len: u32 = 0;
    if read_user_into(&mut len, optlen).is_err() {
        return Some(EFAULT);
    }
    match optname {
        // `SO_PASSCRED` (16): what `setsockopt` recorded.
        16 => {
            let on = i32::from(super::unixsock::passcred_of(fd)?);
            if (len as usize) < 4 || !validate_user_ptr(optval, 4) {
                return Some(EFAULT);
            }
            if write_user_val(optval, &on).is_err() || write_user_val(optlen, &4u32).is_err() {
                return Some(EFAULT);
            }
            Some(0)
        }
        // A 12-byte `struct ucred`, not the 4-byte int most options use.
        SO_PEERCRED => {
            let cred = super::unixsock::peer_cred_of(fd)?;
            let out = Ucred { pid: cred.pid, uid: cred.uid, gid: cred.gid };
            let sz = core::mem::size_of::<Ucred>();
            if (len as usize) < sz || !validate_user_ptr(optval, sz) {
                return Some(EFAULT);
            }
            if write_user_val(optval, &out).is_err() || write_user_val(optlen, &(sz as u32)).is_err() {
                return Some(EFAULT);
            }
            Some(0)
        }
        // `SO_PEERPIDFD` (Linux 6.5): a new pidfd for the peer captured at connect,
        // close-on-exec. zbus reads it into `ConnectionCredentials.process_fd`; the
        // generic path below used to answer it 0, so zbus "owned" fd 0 and closed
        // it — the process's stdin, or in Firefox the IPC socket that reused fd 0
        // (FIREFOX_KIOSK_PIPE_LEAKS.md).
        // A kernel built without pidfds (`sc-pidfd`, off in the tokio runtimes) does not know the option: Linux says
        // ENOPROTOOPT, and `EOPNOTSUPP` is the nearest name this errno table has (as `SO_PEERCRED` below).
        #[cfg(not(feature = "sc-pidfd"))]
        SO_PEERPIDFD => Some(EOPNOTSUPP),
        #[cfg(feature = "sc-pidfd")]
        SO_PEERPIDFD => {
            let cred = super::unixsock::peer_cred_of(fd)?;
            if (len as usize) < 4 || !validate_user_ptr(optval, 4) {
                return Some(EINVAL);
            }
            if cred.pid == 0 {
                return Some(ENODATA);
            }
            if akuma_exec::process::lookup_process_shared(cred.pid).is_none() {
                return Some(ESRCH);
            }
            let Some(proc) = akuma_exec::process::current_process_shared() else {
                return Some(ESRCH);
            };
            let pidfd = proc.alloc_fd(akuma_exec::process::FileDescriptor::PidFd(
                super::pidfd::pidfd_create(cred.pid),
            ));
            proc.set_cloexec(pidfd);
            let v = pidfd as i32;
            if write_user_val(optval, &v).is_err() || write_user_val(optlen, &4u32).is_err() {
                let _ = super::fs::sys_close(pidfd);
                return Some(EFAULT);
            }
            Some(0)
        }
        SO_TYPE => {
            let ty = super::unixsock::sock_type_of(fd)?;
            if (len as usize) < 4 || !validate_user_ptr(optval, 4) {
                return Some(EFAULT);
            }
            if write_user_val(optval, &ty).is_err() || write_user_val(optlen, &4u32).is_err() {
                return Some(EFAULT);
            }
            Some(0)
        }
        _ => None,
    }
}

/// `recvmsg` on an AF_UNIX fd, reachable on every build.
///
/// The `msghdr`/iovec unpacking used to live only inside the `smoltcp`-gated
/// `sys_recvmsg`, so a rump-only build answered `ENETDOWN` for a unix socket.
/// Factored out here so both dispatch paths share one implementation.
pub(super) fn unix_recvmsg_entry(fd: u32, msg_ptr: UserAddr, flags: i32) -> u64 {
    let msg_ptr = msg_ptr.get();
    if !validate_user_ptr(msg_ptr, core::mem::size_of::<MsgHdr>()) {
        return EFAULT;
    }
    let mut msg = MsgHdr::default();
    if read_user_into(&mut msg, msg_ptr).is_err() {
        return EFAULT;
    }
    let iov_size = msg.msg_iovlen as usize * core::mem::size_of::<super::fs::IoVec>();
    if msg.msg_iovlen != 0 && !validate_user_ptr(msg.msg_iov, iov_size) {
        return EFAULT;
    }
    let mut iovs = alloc::vec![super::fs::IoVec { iov_base: 0, iov_len: 0 }; msg.msg_iovlen as usize];
    if msg.msg_iovlen != 0 && copy_from_user(as_user_bytes_mut(&mut iovs), msg.msg_iov).is_err() {
        return EFAULT;
    }
    flat(unix_recvmsg(fd, UserAddr::new(msg_ptr), &mut msg, &iovs, flags))
}

/// `sendmsg` on an AF_UNIX fd: gather every iovec, then one framed send.
///
/// The destination comes from `msg_name`/`msg_namelen`, which is how a datagram
/// `sendmsg` addresses an unconnected socket — the same field `sendto` passes
/// separately. Ignoring it would make `sendmsg` work on connected sockets only,
/// silently, and datagram libraries reach for `sendmsg` precisely when they have
/// both a destination and multiple buffers.
// Every caller is `#[cfg(feature = "smoltcp")]`, so this carries the same gate.
// It was ungated while this file lived in the binary and the workspace's
// `dead_code = "deny"` did not catch it; as a crate it does.
#[cfg(feature = "smoltcp")]
fn unix_sendmsg(fd: u32, msg: &MsgHdr, iovs: &[super::fs::IoVec], flags: i32) -> SysResult {
    let dest = super::unixsock::read_dest(UserAddr::new(msg.msg_name), msg.msg_namelen as usize)?;
    let buf = gather_iovecs(iovs)?;
    let anc = read_scm_rights(msg)?;
    Ok(super::unixsock::unix_sendto_anc(fd, &buf, dest.as_ref(), flags & MSG_DONTWAIT != 0, anc))
}

/// Linux's `optmem_max` default: the largest control buffer `sendmsg` reads.
#[cfg(feature = "smoltcp")]
const MAX_CONTROL: u64 = 20480;

/// The `SCM_RIGHTS` descriptors in a `sendmsg` control buffer, referenced and
/// ready to ride on the message. No control buffer is no descriptors.
#[cfg(feature = "smoltcp")]
fn read_scm_rights(msg: &MsgHdr) -> Result<super::unixsock::InFlight, Errno> {
    if msg.msg_control == 0 || msg.msg_controllen == 0 {
        return Ok(super::unixsock::InFlight::none());
    }
    if msg.msg_controllen > MAX_CONTROL {
        return Err(Errno::ENOBUFS);
    }
    let len = msg.msg_controllen as usize;
    if !validate_user_ptr(msg.msg_control, len) {
        return Err(Errno::EFAULT);
    }
    let Ok(control) = read_user_vec(msg.msg_control, len, MAX_CONTROL as usize) else { return Err(Errno::EFAULT) };
    let fds = akuma_net_unix::scm::parse_rights(&control).map_err(Errno::new)?;
    if fds.is_empty() {
        return Ok(super::unixsock::InFlight::none());
    }
    super::unixsock::scm_take(&fds)
}

/// `recvmsg` on an AF_UNIX fd: one framed receive, then scatter across the
/// iovecs. Writes `msg_flags`/`msg_controllen` back through `msg_ptr`.
fn unix_recvmsg(fd: u32, msg_ptr: UserAddr, msg: &mut MsgHdr, iovs: &[super::fs::IoVec], flags: i32) -> SysResult {
    let msg_ptr = msg_ptr.get();
    let capacity: usize = iovs.iter().map(|v| v.iov_len).sum();
    let mut kbuf = if capacity == 0 {
        alloc::vec::Vec::new()
    } else {
        match alloc_net_bounce(capacity) {
            Some(b) => b,
            None => return Err(Errno::ENOMEM),
        }
    };
    let (ret, truncated, mut anc, creds) = super::unixsock::unix_recv_anc(
        fd,
        &mut kbuf,
        flags & MSG_DONTWAIT != 0,
        flags & MSG_PEEK != 0,
    );
    if (ret as i64) < 0 {
        super::unixsock::scm_release(anc);
        return Ok(ret);
    }
    let n = (ret as usize).min(kbuf.len());
    let written = match scatter_iovecs(iovs, &kbuf[..n]) {
        Ok(w) => w,
        Err(e) => {
            super::unixsock::scm_release(anc);
            return Err(e);
        }
    };

    // `SCM_RIGHTS`: as many descriptors as the control buffer holds are
    // installed; the rest are closed and `MSG_CTRUNC` says so (Linux's
    // `scm_detach_fds`). `msg_controllen` always comes back as what was
    // written — zero when nothing was — never as the caller's stale value,
    // which it would otherwise parse as a cmsg header.
    use akuma_net_unix::scm;
    let cap = if msg.msg_control == 0 { 0 } else { msg.msg_controllen as usize };
    // `SCM_CREDENTIALS` first, then `SCM_RIGHTS` — Linux's `scm_recv` order.
    // Credentials that do not fit set `MSG_CTRUNC`, as `put_cmsg` does.
    let mut creds_used = 0;
    let mut ctrunc = false;
    if let Some(c) = creds {
        if cap >= scm::CREDS_SPACE {
            if copy_to_user(msg.msg_control, &scm::encode_creds(c)).is_err() {
                super::unixsock::scm_release(anc);
                return Err(Errno::EFAULT);
            }
            creds_used = scm::CREDS_SPACE;
        } else {
            ctrunc = true;
        }
    }
    let cap_rights = cap - creds_used;
    let fit = scm::rights_fit(cap_rights, anc.len());
    ctrunc |= fit < anc.len();
    super::unixsock::scm_release(anc.split_off(fit));
    let fds = super::unixsock::scm_install(anc, flags & scm::MSG_CMSG_CLOEXEC != 0);
    let (control, used) = scm::encode_rights(&fds, cap_rights);
    if used > 0 && copy_to_user(msg.msg_control + creds_used as u64, &control).is_err() {
        return Err(Errno::EFAULT);
    }
    msg.msg_controllen = (creds_used + used) as u64;
    msg.msg_flags = if truncated { MSG_TRUNC } else { 0 } | if ctrunc { scm::MSG_CTRUNC } else { 0 };
    if write_user_val(msg_ptr, msg).is_err() {
        return Err(Errno::EFAULT);
    }
    Ok(written as u64)
}

#[cfg(feature = "smoltcp")]
pub(super) fn sys_sendmsg(fd: u32, msg_ptr: UserAddr, _flags: i32) -> u64 {
    let msg_ptr = msg_ptr.get();
    if !validate_user_ptr(msg_ptr, core::mem::size_of::<MsgHdr>()) { return EFAULT; }
    let mut msg = MsgHdr::default();
    if read_user_into(&mut msg, msg_ptr).is_err() {
        return EFAULT;
    }

    // Linux's `UIO_MAXIOV`. Unbounded, a hostile `msg_iovlen` reached the
    // infallible `vec!` below: up to 64 GiB of iovecs on a `u32` count.
    if msg.msg_iovlen > UIO_MAXIOV { return EMSGSIZE; }
    let iov_size = msg.msg_iovlen as usize * core::mem::size_of::<super::fs::IoVec>();
    if msg.msg_iovlen != 0 && !validate_user_ptr(msg.msg_iov, iov_size) { return EFAULT; }
    let mut iovs = alloc::vec![super::fs::IoVec { iov_base: 0, iov_len: 0 }; msg.msg_iovlen as usize];
    if msg.msg_iovlen != 0 && copy_from_user(as_user_bytes_mut(&mut iovs), msg.msg_iov).is_err() {
        return EFAULT;
    }

    // AF_UNIX: handled BEFORE dropping the BKL (the pipe paths must not run in
    // the BKL-free window — see sys_sendto) and BEFORE the `iovs[0]`-only
    // shortcut below, because that shortcut is what silently dropped every
    // iovec past the first. Also before the `iov_len == 0` early return: a
    // zero-length message on a framed socket is a real, deliverable datagram,
    // and returning 0 without sending it makes the peer wait forever.
    if fd_is_unix_socket(fd) {
        return flat(unix_sendmsg(fd, &msg, &iovs, _flags));
    }

    let _net_bkl = NetBklGuard::new();

    // Every iovec, coalesced: this sent `iovs[0]` alone until the amd64
    // kernel's own `sendmsg` — which gathered — folded into it (2026-11-11).
    let kernel_buf = match gather_iovecs(&iovs) {
        Ok(b) => b,
        Err(e) => return e.ret(),
    };
    if kernel_buf.is_empty() { return 0; }

    let idx = match get_socket_from_fd(fd) {
        Some(i) => i,
        None => return not_a_socket(fd),
    };

    if socket::is_message_socket(idx) {
        let dest = if msg.msg_name != 0 && msg.msg_namelen >= 16 {
            if !validate_user_ptr(msg.msg_name, msg.msg_namelen as usize) { return EFAULT; }
            let mut sa = SockAddrIn::default();
            let _ = copy_from_user(
                &mut as_user_bytes_mut(core::slice::from_mut(&mut sa))[..16],
                msg.msg_name,
            );
            let a = sa.to_addr();
            if !egress_allowed(idx, a.ip) {
                return neg_errno(libc_errno::EACCES);
            }
            a
        } else {
            match socket::udp_default_peer(idx) {
                Some(peer) => peer,
                None => return neg_errno(libc_errno::EDESTADDRREQ),
            }
        };
        match socket::socket_send_udp(idx, &kernel_buf, dest) {
            Ok(n) => n as u64,
            Err(e) => neg_errno(e),
        }
    } else {
        let result = socket::socket_send(idx, &kernel_buf, fd_is_nonblock(fd));
        if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
            match &result {
                Ok(n) => akuma_primitives::tprint!(96, "[TCP] sendmsg fd={} len={} sent={}\n", fd, kernel_buf.len(), n),
                Err(e) => akuma_primitives::tprint!(64, "[TCP] sendmsg fd={} err={}\n", fd, e),
            }
        }
        match result {
            Ok(n) => {
                // Short write == transmit buffer filled; re-arm the EPOLLOUT
                // edge (see `epoll_on_fd_write_blocked`).
                if n < kernel_buf.len() {
                    super::poll::epoll_on_fd_write_blocked(fd);
                }
                n as u64
            }
            Err(e) => {
                if e == libc_errno::EAGAIN {
                    super::poll::epoll_on_fd_write_blocked(fd);
                }
                neg_errno(e)
            }
        }
    }
}

// Rump-only build (no smoltcp): the box-0 `rump_server` replies to every sysproxy
// request via `dosend` → `sendmsg(MSG_NOSIGNAL)` on its fd-3 UnixSocket channel
// (only the initial banner uses plain `send`). rump_server is excluded from box
// interception, so those `sendmsg`s fall through to here. Write every iovec to the
// tx pipe so the full frame (header + payload) reaches the kernel; without this the
// handshake RESP — and all proxied-syscall replies — never arrive and box 0's rump
// stack never comes up. A real AF_INET socket cannot exist without smoltcp → EBADF.
#[cfg(not(feature = "smoltcp"))]
pub(super) fn sys_sendmsg(fd: u32, msg_ptr: UserAddr, _flags: i32) -> u64 {
    let msg_ptr = msg_ptr.get();
    if !fd_is_unix_socket(fd) {
        return EBADF;
    }
    if !validate_user_ptr(msg_ptr, core::mem::size_of::<MsgHdr>()) { return EFAULT; }
    let mut msg = MsgHdr::default();
    if read_user_into(&mut msg, msg_ptr).is_err() {
        return EFAULT;
    }
    if msg.msg_iovlen == 0 { return 0; }
    let iov_size = msg.msg_iovlen as usize * core::mem::size_of::<super::fs::IoVec>();
    if !validate_user_ptr(msg.msg_iov, iov_size) { return EFAULT; }
    let mut iovs = alloc::vec![super::fs::IoVec { iov_base: 0, iov_len: 0 }; msg.msg_iovlen as usize];
    if copy_from_user(as_user_bytes_mut(&mut iovs), msg.msg_iov).is_err() {
        return EFAULT;
    }
    // Coalesce ALL iovecs into a SINGLE pipe write so the reader (the rump
    // sysproxy client) is woken exactly once, with the complete reply frame.
    // Writing each iovec separately (header, then payload) makes `pipe_write`
    // fire a waker after the header; that SGI can preempt this server thread
    // mid-reply, so the client wakes on a partial frame, can't finish
    // `read_exact`, and blocks again — an extra ~10 ms-tick scheduler round trip
    // per reply (the `blk=.../2` seen in traces). One write = one wake = one
    // client block. The pipe is a byte stream and the client reads exactly
    // `rsp_len` bytes, so concatenation is wire-identical.
    // (See docs/archive/RUMP_SYSPROXY_LATENCY_FIX.md Phase 3q.)
    let tx = {
        let proc = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return EBADF };
        match proc.get_fd(fd) {
            Some(akuma_exec::process::FileDescriptor::UnixSocket { tx, .. }) => tx,
            _ => return EBADF,
        }
    };
    // Checked, and bounded: the sum of caller-chosen lengths wrapped silently
    // (release builds do not check overflow) and then sized a kernel buffer.
    let Some(total_len) = iovs.iter().try_fold(0usize, |acc, v| acc.checked_add(v.iov_len)) else {
        return EMSGSIZE;
    };
    if total_len == 0 { return 0; }
    if total_len > (1 << 20) { return EMSGSIZE; }
    let mut buf = alloc::vec::Vec::new();
    if buf.try_reserve_exact(total_len).is_err() { return ENOMEM; }
    buf.resize(total_len, 0u8);
    let mut off = 0usize;
    for iov in &iovs {
        let len = iov.iov_len;
        if len == 0 { continue; }
        if copy_from_user(&mut buf[off..off + len], iov.iov_base).is_err() {
            return EFAULT;
        }
        off += len;
    }
    // Write-all: the "one write = one complete frame" invariant above is what keeps the
    // client's `read_exact(rsp_len)` in sync, and pipes are capped at `PIPE_CAPACITY`, so
    // a plain `pipe_write` may accept only part of a large reply. Returning that short
    // count would leave the client waiting on bytes this server already discarded.
    match super::pipe::pipe_write_all_blocking(tx, &buf) {
        Ok(()) => total_len as u64,
        Err(e) => (-i64::from(e)) as u64,
    }
}

#[cfg(feature = "smoltcp")]
pub(super) fn sys_recvmsg(fd: u32, msg_ptr: UserAddr, _flags: i32) -> u64 {
    let msg_ptr = msg_ptr.get();
    if !validate_user_ptr(msg_ptr, core::mem::size_of::<MsgHdr>()) { return EFAULT; }
    let mut msg = MsgHdr::default();
    if read_user_into(&mut msg, msg_ptr).is_err() {
        return EFAULT;
    }

    // Linux's `UIO_MAXIOV`. Unbounded, a hostile `msg_iovlen` reached the
    // infallible `vec!` below: up to 64 GiB of iovecs on a `u32` count.
    if msg.msg_iovlen > UIO_MAXIOV { return EMSGSIZE; }
    let iov_size = msg.msg_iovlen as usize * core::mem::size_of::<super::fs::IoVec>();
    if msg.msg_iovlen != 0 && !validate_user_ptr(msg.msg_iov, iov_size) { return EFAULT; }
    let mut iovs = alloc::vec![super::fs::IoVec { iov_base: 0, iov_len: 0 }; msg.msg_iovlen as usize];
    if msg.msg_iovlen != 0 && copy_from_user(as_user_bytes_mut(&mut iovs), msg.msg_iov).is_err() {
        return EFAULT;
    }

    // AF_UNIX: handled before the BKL drop (see sys_sendto) and before the
    // `iovs[0]`-only shortcut, which filled the first iovec and left every
    // other one untouched — so a caller reading a fixed header into iov[0] and
    // a payload into iov[1] got the header and silently nothing else.
    if fd_is_unix_socket(fd) {
        return flat(unix_recvmsg(fd, UserAddr::new(msg_ptr), &mut msg, &iovs, _flags));
    }

    // Every iovec's capacity, scattered back below: this filled `iovs[0]`
    // alone until the amd64 kernel's own `recvmsg` folded into it (2026-11-11).
    let total = iovs.iter().fold(0usize, |a, v| a.saturating_add(v.iov_len));
    if total == 0 { return 0; }

    // Past the pipe-backed unix-socket branch: safe to drop the BKL (see sys_sendto).
    let _net_bkl = NetBklGuard::new();

    let mut kernel_buf = match alloc_net_bounce(total) {
        Some(b) => b,
        None => return ENOMEM,
    };

    let idx = match get_socket_from_fd(fd) {
        Some(i) => i,
        None => return not_a_socket(fd),
    };
    if _flags & MSG_ERRQUEUE != 0 {
        return neg_errno(libc_errno::EAGAIN);
    }
    let nonblock = fd_is_nonblock(fd);

    if socket::is_message_socket(idx) {
        if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
            akuma_primitives::tprint!(96, "[UDP] recvmsg: fd={} buflen={} nonblock={}\n", fd, kernel_buf.len(), nonblock);
        }
        match recv_message(idx, &mut kernel_buf, nonblock) {
            Ok((n, from)) => {
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                    let ip = from.ip;
                    akuma_primitives::tprint!(96, "[UDP] recvmsg OK: {} bytes from {}.{}.{}.{}:{}\n",
                        n, ip[0], ip[1], ip[2], ip[3], from.port);
                }
                let n = match scatter_iovecs(&iovs, &kernel_buf[..n]) {
                    Ok(n) => n,
                    Err(e) => return e.ret(),
                };
                if msg.msg_name != 0 && msg.msg_namelen >= core::mem::size_of::<SockAddrIn>() as u32
                    && validate_user_ptr(msg.msg_name, core::mem::size_of::<SockAddrIn>()) {
                        let sa = SockAddrIn::from_addr(&from);
                        let _ = write_user_val(msg.msg_name, &sa);
                        msg.msg_namelen = core::mem::size_of::<SockAddrIn>() as u32;
                    }
                msg.msg_controllen = 0;
                msg.msg_flags = 0;
                // Copy msg back to user
                let _ = write_user_val(msg_ptr, &msg);
                n as u64
            }
            Err(e) => {
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED && e != libc_errno::EAGAIN {
                    akuma_primitives::tprint!(64, "[UDP] recvmsg error: {}\n", e);
                }
                neg_errno(e)
            }
        }
    } else {
        match socket::socket_recv(idx, &mut kernel_buf, nonblock) {
            Ok(n) => {
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                    akuma_primitives::tprint!(96, "[TCP] recvmsg fd={} got={}\n", fd, n);
                }
                let n = match scatter_iovecs(&iovs, &kernel_buf[..n]) {
                    Ok(n) => n,
                    Err(e) => return e.ret(),
                };
                msg.msg_controllen = 0;
                msg.msg_flags = 0;
                let _ = write_user_val(msg_ptr, &msg);
                // Reset EPOLLET edge — BoringSSL reads one TLS record at a time without
                // draining to EAGAIN, so we reset after every successful read.
                super::poll::epoll_on_fd_drained(fd);
                n as u64
            }
            Err(e) => {
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                    akuma_primitives::tprint!(64, "[TCP] recvmsg fd={} err={}\n", fd, e);
                }
                if e == libc_errno::EAGAIN {
                    super::poll::epoll_on_fd_drained(fd);
                }
                neg_errno(e)
            }
        }
    }
}

// Every caller is `#[cfg(feature = "smoltcp")]`, so this carries the same gate.
// It was ungated while this file lived in the binary and the workspace's
// `dead_code = "deny"` did not catch it; as a crate it does.
#[cfg(feature = "smoltcp")]
pub(super) fn get_socket_from_fd(fd: u32) -> Option<usize> {
    let proc = akuma_exec::process::current_process_shared()?;
    if let Some(akuma_exec::process::FileDescriptor::Socket(idx)) = proc.get_fd(fd) { Some(idx) } else { None }
}

/// Linux's `UIO_MAXIOV`: the most iovecs one `sendmsg`/`recvmsg` may name.
#[cfg(feature = "smoltcp")]
const UIO_MAXIOV: u32 = 1024;

/// The errno for an `fd` [`get_socket_from_fd`] did not resolve: `EBADF` when
/// no such descriptor is open, `ENOTSOCK` when it is open and is something
/// else, as Linux answers. Every AF_INET call answered `EBADF` for both until
/// the amd64 kernel's own socket arms were folded into these (2026-11-11);
/// that kernel had always said `ENOTSOCK`, and `bind(1, ..)` is how a caller
/// learns its descriptor is a pipe rather than a socket.
#[cfg(feature = "smoltcp")]
pub(super) fn not_a_socket(fd: u32) -> u64 {
    let open = akuma_exec::process::current_process_shared().is_some_and(|p| p.get_fd(fd).is_some());
    if open { ENOTSOCK } else { EBADF }
}

pub(super) fn fd_is_nonblock(fd: u32) -> bool {
    akuma_exec::process::current_process_shared().is_some_and(|p| p.is_nonblock(fd))
}

/// True if `fd` is one endpoint of an AF_UNIX socketpair (backed by two kernel
/// pipes, not a smoltcp `Socket`). The socket send/recv syscalls route these to
/// the backing pipes with plain read(2)/write(2) semantics — libstd's
/// `fork`+exec child-spawn handshake reads its `SOCK_SEQPACKET` socketpair via
/// `recvmsg`, which otherwise hit the `get_socket_from_fd` → `None` → `EBADF`
/// path and surfaced as `the CLOEXEC pipe failed: … Bad file descriptor`
/// (docs/RUST_TOOLCHAIN.md §4d).
pub(super) fn fd_is_unix_socket(fd: u32) -> bool {
    akuma_exec::process::current_process_shared().is_some_and(|p| {
        matches!(p.get_fd(fd), Some(akuma_exec::process::FileDescriptor::UnixSocket { .. }))
    })
}

#[cfg(feature = "smoltcp")]
pub(super) fn socket_get_udp_handle(idx: usize) -> Option<akuma_net::smoltcp_net::SocketHandle> {
    socket::with_socket(idx, |sock| {
        if let socket::SocketType::Datagram { handle, .. } = &sock.inner {
            Some(*handle)
        } else {
            None
        }
    }).flatten()
}

#[cfg(feature = "smoltcp")]
pub(super) fn socket_recv_queue_size(idx: usize) -> usize {
    socket::with_socket(idx, |sock| {
        match &sock.inner {
            socket::SocketType::Stream(h) => {
                akuma_net::smoltcp_net::with_network(|net| {
                    net.sockets.get::<smoltcp::socket::tcp::Socket>(*h).recv_queue()
                }).unwrap_or(0)
            }
            socket::SocketType::Datagram { handle, .. } => {
                akuma_net::smoltcp_net::with_network(|net| {
                    net.sockets.get::<smoltcp::socket::udp::Socket>(*handle).recv_queue()
                }).unwrap_or(0)
            }
            _ => 0,
        }
    }).unwrap_or(0)
}

#[cfg(feature = "smoltcp")]
pub(super) fn socket_can_recv_tcp(idx: usize) -> bool {
    // A listening fd is readable when a connection is waiting to be accepted,
    // and asking that question is also what reaps backlog handles that died
    // before anyone accepted them — the maintenance that keeps the port
    // answering at all (`listener_refresh`). It has to run on the poller's path
    // and not just `accept`'s, because an event-driven server (nginx) never
    // calls `accept` until a poll tells it to. Called with no socket-table lock
    // held: `listener_ready` takes that lock itself.
    if let Some(ready) = akuma_net::socket::listener_ready(idx) {
        if akuma_config::SYSCALL_DEBUG_EPOLL_EDGE {
            let (listening, pending, dead) =
                akuma_net::socket::listener_backlog_census(idx).unwrap_or((0, 0, 0));
            akuma_primitives::tprint!(160, "[epoll-listener] idx={} ready={} backlog={}/{}/{}\n",
                idx, ready, listening, pending, dead);
        }
        return ready;
    }
    socket::with_socket(idx, |sock| {
        match &sock.inner {
            socket::SocketType::Stream(h) => {
                let was_connected = sock.was_connected;
                akuma_net::smoltcp_net::with_network(|net| {
                    let s = net.sockets.get::<smoltcp::socket::tcp::Socket>(*h);
                    // Report readable when:
                    //   - data is buffered (can_recv), OR
                    //   - the peer sent FIN on a connection that was UP, so that
                    //     recv() returns 0 (EOF) and the app can clean up.
                    //
                    // Do NOT use !is_active() here: a Closed smoltcp socket (e.g. after TCP
                    // timeout or RST) would permanently signal EPOLLIN even with no data,
                    // causing the caller to spin recv() → EAGAIN → epoll → EPOLLIN → ...
                    // Instead, a fully-dead socket is reported via EPOLLHUP in
                    // epoll_check_fd_readiness.
                    //
                    // The `is_active() && !may_recv()` pair this used to test was ALSO true
                    // in SynSent, so a socket mid-handshake was advertised as readable-at-EOF
                    // — see `tcp_reached_established`, which is what makes the difference.
                    akuma_net::socket::tcp_recv_ready(s.can_recv(), s.may_recv(), s.state(), was_connected)
                }).unwrap_or(false)
            }
            // Listeners are handled before the table lock is taken — see above.
            _ => false,
        }
    }).unwrap_or(false)
}

#[cfg(feature = "smoltcp")]
pub(super) fn socket_can_send_tcp(idx: usize) -> bool {
    socket::with_socket(idx, |sock| {
        if let socket::SocketType::Stream(h) = &sock.inner {
            akuma_net::smoltcp_net::with_network(|net| {
                let s = net.sockets.get::<smoltcp::socket::tcp::Socket>(*h);
                s.can_send()
            }).unwrap_or(false)
        } else {
            false
        }
    }).unwrap_or(false)
}

/// smoltcp TCP state as a static string, for `akuma_primitives::tprint!` — no allocation, so it is
/// safe on the console path (`docs/reference/subsystems/console.md`).
#[cfg(feature = "smoltcp")]
pub(super) fn socket_tcp_state_str(idx: usize) -> &'static str {
    socket::with_socket(idx, |sock| {
        if let socket::SocketType::Stream(h) = &sock.inner {
            akuma_net::smoltcp_net::with_network(|net| {
                use smoltcp::socket::tcp::State;
                match net.sockets.get::<smoltcp::socket::tcp::Socket>(*h).state() {
                    State::Closed => "Closed",
                    State::Listen => "Listen",
                    State::SynSent => "SynSent",
                    State::SynReceived => "SynReceived",
                    State::Established => "Established",
                    State::FinWait1 => "FinWait1",
                    State::FinWait2 => "FinWait2",
                    State::CloseWait => "CloseWait",
                    State::Closing => "Closing",
                    State::LastAck => "LastAck",
                    State::TimeWait => "TimeWait",
                }
            }).unwrap_or("no-net")
        } else {
            "not-stream"
        }
    }).unwrap_or("no-sock")
}

/// Returns true when the smoltcp socket is completely dead (Closed state).
/// Used to report EPOLLHUP so callers detect connection loss without spinning.
#[cfg(feature = "smoltcp")]
pub(super) fn socket_is_dead_tcp(idx: usize) -> bool {
    socket::with_socket(idx, |sock| {
        if let socket::SocketType::Stream(h) = &sock.inner {
            akuma_net::smoltcp_net::with_network(|net| {
                !net.sockets.get::<smoltcp::socket::tcp::Socket>(*h).is_active()
            }).unwrap_or(false)
        } else {
            false
        }
    }).unwrap_or(false)
}

/// Returns true when the remote peer has closed its write side (sent FIN).
/// Used to report EPOLLRDHUP — signals to libuv that recv() will return EOF.
///
/// The `tcp_reached_established` guard is what keeps this from firing on a
/// socket that is still shaking hands: `may_recv()` is false in SynSent too, so
/// the bare `!may_recv()` this used to be announced "peer closed its write
/// half" on connections the peer had not yet accepted.
#[cfg(feature = "smoltcp")]
pub(super) fn socket_peer_closed_tcp(idx: usize) -> bool {
    socket::with_socket(idx, |sock| {
        if let socket::SocketType::Stream(h) = &sock.inner {
            akuma_net::smoltcp_net::with_network(|net| {
                let s = net.sockets.get::<smoltcp::socket::tcp::Socket>(*h);
                !s.may_recv() && akuma_net::socket::tcp_reached_established(s.state())
            }).unwrap_or(false)
        } else {
            false
        }
    }).unwrap_or(false)
}

#[cfg(all(feature = "smoltcp", feature = "akuma-native"))]
pub(super) fn sys_resolve_host(path_ptr: UserAddr, path_len: usize, res_ptr: UserAddr) -> u64 {
    let path_ptr = path_ptr.get();
    let res_ptr = res_ptr.get();
    let _net_bkl = NetBklGuard::new();
    // A host name is at most 253 bytes; the length sizes a kernel buffer.
    if path_len > 255 { return EINVAL; }
    if !validate_user_ptr(path_ptr, path_len) { return EFAULT; }
    let Ok(kernel_path) = read_user_vec(path_ptr, path_len, 255) else { return EFAULT };
    let host = core::str::from_utf8(&kernel_path).unwrap_or("");
    match akuma_net::dns::resolve_host_blocking(host) {
        Ok(ipv4) => {
            let octets = ipv4.octets();
            if copy_to_user(res_ptr, &octets).is_err() {
                return EFAULT;
            }
            0
        }
        // Custom Akuma syscall: report DNS resolution failure as ENOENT
        // (matches how getaddrinfo's EAI_NONAME maps to ENOENT-flavored errors
        // and is much more useful to userspace than a generic -EPERM).
        Err(_) => ENOENT,
    }
}

#[cfg(all(kernel_tests, feature = "smoltcp"))]
/// Regression for `SO_RCVTIMEO`/`SO_SNDTIMEO` being accepted and dropped.
///
/// Both used to fall through `sys_setsockopt`'s catch-all arm, which returns
/// success and does nothing, and `sys_getsockopt` had no arm for them at all —
/// so a client could not even detect the loss. Meanwhile the blocking paths
/// carried hardcoded caps (30 s recv, 5 s send), so a read the caller believed
/// was bounded to 2 s actually died at 30 s with ETIMEDOUT. Measured
/// 2026-08-17 with `nettest-std rcvtimeo`: readback NONE, fired at 30041 ms.
///
/// Checks the full round trip plus the two POSIX corners: the default is "no
/// timeout", and a zero timeval means "block indefinitely" — not "expire
/// immediately".
pub fn run_socket_timeout_tests() {
    use akuma_exec::process::{register_process, unregister_process, register_thread_pid, unregister_thread_pid, FileDescriptor};

    let _bypass = akuma_exec::process::user_access::BypassValidationGuard::new();

    const SOL_SOCKET: i32 = 1;
    const SO_RCVTIMEO: i32 = 20;
    const SO_SNDTIMEO: i32 = 21;

    let tv_len = core::mem::size_of::<Timeval>() as u32;

    let tid = akuma_exec::threading::current_thread_id();
    let pid = 8032u32;
    register_process(pid, akuma_exec::process::make_test_process(pid));
    register_thread_pid(tid, pid);

    let Some(idx) = socket::alloc_socket(socket::socket_const::SOCK_STREAM) else {
        unregister_thread_pid(tid);
        unregister_process(pid);
        akuma_primitives::safe_print!(128, "[Test] socket_timeout_option_roundtrip SKIPPED (no socket slots)\n");
        return;
    };
    let proc = akuma_exec::process::current_process_shared().unwrap();
    let fd = proc.alloc_fd(FileDescriptor::Socket(idx));

    let mut readback = Timeval::default();
    let mut len_io: u32 = tv_len;

    // Default: no timeout, reported as an all-zero timeval.
    let rc_default = sys_getsockopt(
        fd, SOL_SOCKET, SO_RCVTIMEO,
        &raw mut readback as u64, &raw mut len_io as u64);
    let default_unset = rc_default == 0 && readback == Timeval::default()
        && socket::socket_timeout(idx, true).is_none();

    // 2.5 s round trip.
    let mut want = Timeval { tv_sec: 2, tv_usec: 500_000 };
    let rc_set = sys_setsockopt(
        fd, SOL_SOCKET, SO_RCVTIMEO, &raw mut want as u64, tv_len);
    readback = Timeval::default();
    len_io = tv_len;
    let rc_get = sys_getsockopt(
        fd, SOL_SOCKET, SO_RCVTIMEO, &raw mut readback as u64, &raw mut len_io as u64);
    let roundtrip = rc_set == 0 && rc_get == 0 && readback == want
        && socket::socket_timeout(idx, true) == Some(2_500_000);

    // A zero timeval means "block indefinitely" (POSIX), not "expire now".
    let mut zero = Timeval::default();
    let rc_zero = sys_setsockopt(
        fd, SOL_SOCKET, SO_RCVTIMEO, &raw mut zero as u64, tv_len);
    let zero_means_forever = rc_zero == 0 && socket::socket_timeout(idx, true).is_none();

    // Send side is stored independently of the receive side.
    let mut snd = Timeval { tv_sec: 7, tv_usec: 0 };
    let rc_snd = sys_setsockopt(
        fd, SOL_SOCKET, SO_SNDTIMEO, &raw mut snd as u64, tv_len);
    let send_independent = rc_snd == 0
        && socket::socket_timeout(idx, false) == Some(7_000_000)
        && socket::socket_timeout(idx, true).is_none();

    // `sys_close`, not a bare `remove_socket`: the fd must leave the table with
    // the socket reference it holds. Calling `remove_socket(idx)` directly and
    // leaving the fd behind drops the socket now and drops it AGAIN when the
    // test process is reaped — by which time the freed slot belongs to someone
    // else. That is not hypothetical: the first draft of this test did exactly
    // that and silently destroyed sshd's listener sockets, so every subsequent
    // connection was answered with a RST
    // (`kex_exchange_identification: read: Connection reset by peer`) while
    // sshd sat in a healthy accept loop. `KernelSocket::refs` exists for this
    // hazard; a test must not route around it.
    let _ = super::fs::sys_close(fd);
    unregister_thread_pid(tid);
    unregister_process(pid);

    if default_unset && roundtrip && zero_means_forever && send_independent {
        akuma_primitives::safe_print!(
            160,
            "[Test] socket_timeout_option_roundtrip PASSED (SO_RCVTIMEO/SO_SNDTIMEO set+get, zero=forever, sides independent)\n"
        );
    } else {
        akuma_primitives::safe_print!(
            192,
            "[Test] socket_timeout_option_roundtrip FAILED: default_unset={} roundtrip={} zero_forever={} send_independent={}\n",
            default_unset, roundtrip, zero_means_forever, send_independent
        );
        panic!("SO_RCVTIMEO/SO_SNDTIMEO regression");
    }
}

/// Boot self-test for the net bounce-buffer allocator.
///
/// Verifies the degradation policy that keeps an oversized socket send/recv
/// from aborting the whole kernel under PMM exhaustion (the EC=0x3c `brk #1`
/// crash seen when llama-server streamed HTTP while an 84 MB model had drained
/// a 64 MB VM — the 64 KiB bounce buffer needs 16 *contiguous* pages, which a
/// fragmented pool can't grow into, so the infallible `vec![]` routed through
/// `handle_alloc_error` → `brk #1`). The fix allocates *fallibly* and backs off
/// to a single page, then to ENOMEM — never aborting.
#[cfg(kernel_tests)]
pub fn run_net_bounce_tests() {
    // --- Pure size-plan boundaries (no RAM touched) ---
    // Empty request still yields a >=1-byte plan (never a zero-cap reserve).
    assert_eq!(net_bounce_size_plan(0), [1, 1],
        "empty request must still produce a usable 1-byte buffer");
    // Sub-page request: both attempts are the same small size.
    assert_eq!(net_bounce_size_plan(100), [100, 100],
        "sub-page request needs no single-page fallback distinct from itself");
    // Page-sized request: full == single-page.
    assert_eq!(net_bounce_size_plan(4096), [4096, 4096],
        "page-sized request's fallback equals the full size");
    // Multi-page request: full first, then a single-page (1-free-page) fallback.
    assert_eq!(net_bounce_size_plan(8192), [8192, 4096],
        "multi-page request must fall back to exactly one page");
    // 64 KiB (the dominant streaming case, 16 pages) — the exact size that
    // crashed the kernel; must fall back to a single page.
    assert_eq!(net_bounce_size_plan(NET_BOUNCE_MAX), [NET_BOUNCE_MAX, 4096],
        "the 16-page bounce buffer must offer a single-page fallback");
    // Over the cap: clamped to NET_BOUNCE_MAX, single-page fallback.
    assert_eq!(net_bounce_size_plan(1 << 20), [NET_BOUNCE_MAX, 4096],
        "oversized request is capped at the 64 KiB bounce maximum");

    // --- Real allocation under ample boot memory: correct size + zeroed ---
    let buf = alloc_net_bounce(8192).expect("8 KiB bounce alloc must succeed at boot");
    assert_eq!(buf.len(), 8192, "ample-memory alloc returns the full requested size");
    assert!(buf.iter().all(|&b| b == 0), "bounce buffer must be zero-initialised");

    // Oversized request is capped, not failed.
    let capped = alloc_net_bounce(1 << 20).expect("capped bounce alloc must succeed at boot");
    assert_eq!(capped.len(), NET_BOUNCE_MAX, "oversized request is served at the cap");

    // An empty request is an empty buffer: its length is what callers copy and send.
    let empty = alloc_net_bounce(0).expect("empty bounce alloc must succeed at boot");
    assert!(empty.is_empty(), "a zero-length request must not yield a one-byte buffer");

    akuma_primitives::console::print_str("  [PASS] test_net_bounce_alloc_degradation\n");
}

// ============================================================================
// Family dispatch — AF_UNIX first, then the native (smoltcp) stack
// ============================================================================
//
// These wrappers exist so `src/syscall/mod.rs` can dispatch each socket syscall
// **unconditionally**. Before AF_UNIX had a socket object, the rump-only build
// (no `smoltcp`) sent `bind`/`listen`/`accept`/`connect`/`getsockname`/
// `getpeername` straight to `net_enetdown()`, because the only sockets that
// could exist were AF_INET ones and there was no native stack to serve them.
// That is no longer true: AF_UNIX is smoltcp-free by construction, and it is
// the family box 0's rump sysproxy channel already uses. Leaving the old gating
// in place would give the rump devbox — the *default* devbox — an AF_UNIX
// implementation that could create sockets and then refuse to bind them.
//
// Every wrapper checks "is this fd (or domain) AF_UNIX?" first and routes to
// `unixsock`, which runs entirely with the BKL held (see that module's docs).
// Only when the answer is no does control reach the smoltcp arm and its
// `NetBklGuard`, so the BKL-free window is unchanged for AF_INET traffic and
// never entered for AF_UNIX.

/// `socket(2)`. AF_UNIX is served here; AF_INET falls through to the native
/// stack, or `ENETDOWN` when it is compiled out.
pub(super) fn dispatch_socket(domain: i32, sock_type: i32, proto: i32) -> u64 {
    const AF_UNIX: i32 = 1;
    #[cfg(feature = "sc-private-ns")]
    if super::netlink::is_netlink(domain) {
        return super::netlink::socket(sock_type, proto);
    }
    if super::bt::is_bluetooth(domain) {
        return super::bt::socket(sock_type, proto);
    }
    if domain == AF_UNIX {
        let cloexec = sock_type & 0x8_0000 != 0;
        let nonblock = sock_type & 0x800 != 0;
        return super::unixsock::sys_socket_unix(sock_type, cloexec, nonblock);
    }
    #[cfg(feature = "smoltcp")]
    {
        sys_socket(domain, sock_type, proto)
    }
    #[cfg(not(feature = "smoltcp"))]
    {
        let _ = (domain, sock_type, proto);
        super::net_enetdown()
    }
}

/// `bind(2)`.
pub(super) fn dispatch_bind(fd: u32, addr_ptr: UserAddr, len: usize) -> u64 {
    let addr_ptr = addr_ptr.get();
    #[cfg(feature = "sc-private-ns")]
    if let Some(r) = super::netlink::bind(fd) {
        return r;
    }
    if let Some(h) = super::bt::handle_of(fd) {
        return super::bt::bind(h, UserAddr::new(addr_ptr), len);
    }
    if fd_is_unix_socket(fd) {
        return flat(super::unixsock::sys_bind(fd, UserAddr::new(addr_ptr), len));
    }
    #[cfg(feature = "smoltcp")]
    {
        sys_bind(fd, UserAddr::new(addr_ptr), len)
    }
    #[cfg(not(feature = "smoltcp"))]
    {
        let _ = (fd, addr_ptr, len);
        super::net_enetdown()
    }
}

/// `listen(2)`.
pub(super) fn dispatch_listen(fd: u32, backlog: i32) -> u64 {
    if fd_is_unix_socket(fd) {
        return super::unixsock::sys_listen(fd, backlog);
    }
    #[cfg(feature = "smoltcp")]
    {
        sys_listen(fd, backlog)
    }
    #[cfg(not(feature = "smoltcp"))]
    {
        let _ = (fd, backlog);
        super::net_enetdown()
    }
}

/// `accept(2)` / `accept4(2)`. `flags` is 0 for plain `accept`, which is
/// exactly `accept4`'s contract, so the two share one path.
pub(super) fn dispatch_accept(fd: u32, addr_ptr: UserAddr, len_ptr: UserAddr, flags: u32) -> u64 {
    let addr_ptr = addr_ptr.get();
    let len_ptr = len_ptr.get();
    if fd_is_unix_socket(fd) {
        return super::unixsock::sys_accept(fd, UserAddr::new(addr_ptr), UserAddr::new(len_ptr), flags);
    }
    #[cfg(feature = "smoltcp")]
    {
        sys_accept4(fd, UserAddr::new(addr_ptr), UserAddr::new(len_ptr), flags)
    }
    #[cfg(not(feature = "smoltcp"))]
    {
        let _ = (fd, addr_ptr, len_ptr, flags);
        super::net_enetdown()
    }
}

/// `connect(2)`.
pub(super) fn dispatch_connect(fd: u32, addr_ptr: UserAddr, len: usize) -> u64 {
    let addr_ptr = addr_ptr.get();
    if fd_is_unix_socket(fd) {
        return flat(super::unixsock::sys_connect(fd, UserAddr::new(addr_ptr), len));
    }
    #[cfg(feature = "smoltcp")]
    {
        sys_connect(fd, UserAddr::new(addr_ptr), len)
    }
    #[cfg(not(feature = "smoltcp"))]
    {
        let _ = (fd, addr_ptr, len);
        super::net_enetdown()
    }
}

/// `getsockname` on an HCI socket: the address, truncated to `*len_ptr`.
fn bt_getsockname(handle: u32, addr_ptr: UserAddr, len_ptr: UserAddr) -> u64 {
    let (addr_ptr, len_ptr) = (addr_ptr.get(), len_ptr.get());
    let mut len = [0u8; 4];
    if copy_from_user(&mut len, len_ptr).is_err() {
        return EFAULT;
    }
    let addr = super::bt::sockname(handle);
    let n = (u32::from_ne_bytes(len) as usize).min(addr.len());
    if copy_to_user(addr_ptr, &addr[..n]).is_err()
        || copy_to_user(len_ptr, &(addr.len() as u32).to_ne_bytes()).is_err()
    {
        return EFAULT;
    }
    0
}

/// `getsockname(2)`.
pub(super) fn dispatch_getsockname(fd: u32, addr_ptr: UserAddr, len_ptr: UserAddr) -> u64 {
    if let Some(h) = super::bt::handle_of(fd) {
        return bt_getsockname(h, addr_ptr, len_ptr);
    }
    let addr_ptr = addr_ptr.get();
    let len_ptr = len_ptr.get();
    if fd_is_unix_socket(fd) {
        return super::unixsock::sys_getsockname(fd, UserAddr::new(addr_ptr), UserAddr::new(len_ptr));
    }
    #[cfg(feature = "smoltcp")]
    {
        sys_getsockname(fd, UserAddr::new(addr_ptr), UserAddr::new(len_ptr))
    }
    #[cfg(not(feature = "smoltcp"))]
    {
        let _ = (fd, addr_ptr, len_ptr);
        super::net_enetdown()
    }
}

/// `getpeername(2)`.
pub(super) fn dispatch_getpeername(fd: u32, addr_ptr: UserAddr, len_ptr: UserAddr) -> u64 {
    let addr_ptr = addr_ptr.get();
    let len_ptr = len_ptr.get();
    if fd_is_unix_socket(fd) {
        return super::unixsock::sys_getpeername(fd, UserAddr::new(addr_ptr), UserAddr::new(len_ptr));
    }
    #[cfg(feature = "smoltcp")]
    {
        sys_getpeername(fd, UserAddr::new(addr_ptr), UserAddr::new(len_ptr))
    }
    #[cfg(not(feature = "smoltcp"))]
    {
        let _ = (fd, addr_ptr, len_ptr);
        super::net_enetdown()
    }
}

// ============================================================================
// Read-only network ioctls (SIOCGIF*) — `ifconfig`/`ip addr` support
// ============================================================================
//
// Two synthetic interfaces: `lo` (fixed) and `eth0` (the smoltcp interface's
// live IP/netmask/MAC/MTU via `interface_snapshot()`). Dispatched by
// `term::sys_ioctl` (the one place all `ioctl(2)` cmds are routed by number,
// regardless of subsystem — audio/tty/tun-tap already live there) matching on
// the `pub(super)` cmd constants below; these are query-only (`SIOCS*`
// counterparts are not implemented, nothing here mutates state).

#[cfg(feature = "smoltcp")]
pub(super) const SIOCGIFCONF: u32 = 0x8912;
#[cfg(feature = "smoltcp")]
pub(super) const SIOCGIFFLAGS: u32 = 0x8913;
#[cfg(feature = "smoltcp")]
pub(super) const SIOCGIFADDR: u32 = 0x8915;
#[cfg(feature = "smoltcp")]
pub(super) const SIOCGIFBRDADDR: u32 = 0x8919;
#[cfg(feature = "smoltcp")]
pub(super) const SIOCGIFNETMASK: u32 = 0x891b;
#[cfg(feature = "smoltcp")]
pub(super) const SIOCGIFMTU: u32 = 0x8921;
#[cfg(feature = "smoltcp")]
pub(super) const SIOCGIFHWADDR: u32 = 0x8927;
#[cfg(feature = "smoltcp")]
pub(super) const SIOCGIFINDEX: u32 = 0x8933;

/// The two synthetic interfaces (`lo` fixed, `eth0` from the live smoltcp
/// snapshot). The layout below — netmask/broadcast math, the `IFF_*` combos,
/// the `struct ifreq` stride — is [`akuma_syscalls_net`], shared with the
/// amd64 port. This function is just the `interface_snapshot()` read.
#[cfg(feature = "smoltcp")]
fn net_ifaces() -> [akuma_syscalls_net::Interface; 2] {
    let info = akuma_net::smoltcp_net::interface_snapshot();
    [
        akuma_syscalls_net::Interface::loopback(),
        akuma_syscalls_net::Interface::ethernet(
            info.ip,
            info.prefix_len,
            info.mac,
            u32::from(info.mtu),
        ),
    ]
}

/// `SIOCGIFFLAGS` / `SIOCGIFADDR` / `SIOCGIFNETMASK` / `SIOCGIFBRDADDR` /
/// `SIOCGIFMTU` / `SIOCGIFHWADDR`: read the requested `ifr_name` from `arg`
/// (`struct ifreq`, offset 0), write the cmd-specific union member at `arg+16`.
#[cfg(feature = "smoltcp")]
pub(super) fn sys_ioctl_siocgifreq(cmd: u32, arg: u64) -> u64 {
    let mut req_name = [0u8; 16];
    if read_user_into(&mut req_name, arg).is_err() {
        return EFAULT;
    }
    let ifaces = net_ifaces();
    let mut union = [0u8; 24];
    match akuma_syscalls_net::siocgifreq_reply(cmd, &ifaces, &req_name, &mut union) {
        Ok(n) => {
            let union_ptr = arg + akuma_syscalls_linux::net::IFREQ_UNION_OFFSET as u64;
            if copy_to_user(union_ptr, &union[..n]).is_err() { EFAULT } else { 0 }
        }
        Err(akuma_syscalls_net::ReplyError::NoDevice) => ENODEV,
        Err(akuma_syscalls_net::ReplyError::NotHandled) => ENOTTY,
    }
}

/// `SIOCGIFCONF`: `struct ifconf { int ifc_len; char *ifc_buf; }` (16 bytes on
/// a 64-bit ABI — 4-byte `ifc_len`, 4 bytes padding, 8-byte pointer). Fills
/// `ifc_buf` with one [`akuma_syscalls_net::RECORD_SIZE`]-byte record per
/// interface (as many as fit), then writes the actual byte count back into
/// `ifc_len`. `ifc_buf == NULL` reports the size a full buffer would need.
#[cfg(feature = "smoltcp")]
pub(super) fn sys_ioctl_siocgifconf(arg: u64) -> u64 {
    let mut hdr = IfConfHdr::default();
    if read_user_into(&mut hdr, arg).is_err() {
        return EFAULT;
    }
    let ifaces = net_ifaces();
    let rec_size = akuma_syscalls_net::RECORD_SIZE as u64;

    let written = if hdr.buf == 0 {
        akuma_syscalls_net::siocgifconf_size(&ifaces)
    } else {
        let cap = usize::try_from(hdr.len).unwrap_or(0);
        let fit = akuma_syscalls_net::siocgifconf_capacity(&ifaces, cap);
        for (i, iface) in ifaces.iter().take(fit).enumerate() {
            let rec = akuma_syscalls_net::siocgifconf_record(iface);
            if copy_to_user(hdr.buf + i as u64 * rec_size, &rec).is_err() {
                return EFAULT;
            }
        }
        fit * akuma_syscalls_net::RECORD_SIZE
    };
    if write_user_val(arg, &(written as i32)).is_err() {
        return EFAULT;
    }
    0
}

/// `shutdown(2)`.
///
/// AF_UNIX goes to `unixsock`, which actually closes the `tx` pipe's write end
/// for `SHUT_WR` — previously this returned a bare 0 for every unix fd, so the
/// peer never saw the EOF the caller asked to send.
pub(super) fn dispatch_shutdown(fd: u32, how: i32) -> u64 {
    if fd_is_unix_socket(fd) {
        return super::unixsock::sys_shutdown(fd, how);
    }
    sys_shutdown(fd, how)
}

/// `recvmsg(2)`.
pub(super) fn dispatch_recvmsg(fd: u32, msg_ptr: UserAddr, flags: i32) -> u64 {
    let msg_ptr = msg_ptr.get();
    if fd_is_unix_socket(fd) {
        return unix_recvmsg_entry(fd, UserAddr::new(msg_ptr), flags);
    }
    #[cfg(feature = "smoltcp")]
    {
        sys_recvmsg(fd, UserAddr::new(msg_ptr), flags)
    }
    #[cfg(not(feature = "smoltcp"))]
    {
        let _ = (fd, msg_ptr, flags);
        super::net_enetdown()
    }
}

/// The most messages one `sendmmsg` sends: see [`sys_sendmmsg`].
pub(super) const SENDMMSG_PER_CALL: u32 = 64;

/// `sendmmsg(fd, msgvec, vlen, flags)`: [`sys_sendmsg`] for each `struct mmsghdr` in turn.
///
/// Each entry is a `msghdr` followed by the `u32` `msg_len` this call fills in with that message's byte count.
/// An error on the first message is the call's error; an error later ends the call with the count sent so far.
///
/// At most [`SENDMMSG_PER_CALL`] messages go per call, where Linux takes up to `UIO_MAXIOV` (1024): this call runs
/// under the BKL like `sendmsg` (not on the opt-out list), so the cap bounds one hold to 64 sends instead of 1024.
/// A short count is the call's documented result and callers resend the rest; glibc's resolver does. glibc's resolver sends its A and AAAA queries with one
/// `sendmmsg`, so without it every name lookup in a glibc program failed (`docs/archive/SENDMMSG_MISSING.md`).
pub(super) fn sys_sendmmsg(fd: u32, vec: UserAddr, vlen: u32, flags: i32) -> u64 {
    const HDR: u64 = core::mem::size_of::<MsgHdr>() as u64;
    let base = vec.get();
    let mut sent = 0u32;
    while sent < vlen.min(SENDMMSG_PER_CALL) {
        let entry = base + u64::from(sent) * (HDR + 8);
        let r = sys_sendmsg(fd, UserAddr::new(entry), flags);
        if (r as i64) < 0 {
            return if sent > 0 { u64::from(sent) } else { r };
        }
        if write_user_val(entry + HDR, &(r as u32)).is_err() {
            return if sent > 0 { u64::from(sent) } else { EFAULT };
        }
        sent += 1;
    }
    u64::from(sent)
}

/// `getsockopt(2)`.
pub(super) fn dispatch_getsockopt(fd: u32, level: i32, optname: i32, optval: u64, optlen: u64) -> u64 {
    if let Some(r) = unix_getsockopt(fd, level, optname, optval, optlen) {
        return r;
    }
    #[cfg(feature = "smoltcp")]
    {
        sys_getsockopt(fd, level, optname, optval, optlen)
    }
    #[cfg(not(feature = "smoltcp"))]
    {
        let _ = (fd, level, optname, optval, optlen);
        super::net_enetdown()
    }
}

/// `setsockopt(2)`.
///
/// No unix-specific options are implemented, but a unix fd must not get
/// `ENETDOWN` for one either: `SO_SNDBUF`/`SO_RCVBUF`/`SO_PASSCRED` are things
/// a client sets opportunistically and ignores the result of, and a hard error
/// makes a library treat the socket as broken. Accepted-and-ignored is what
/// Linux effectively does for the ones that do not apply.
pub(super) fn dispatch_setsockopt(fd: u32, level: i32, optname: i32, optval: u64, optlen: u32) -> u64 {
    if fd_is_unix_socket(fd) {
        // `SO_PASSCRED` is the one that changes behaviour: it makes every
        // message this socket receives carry the sender's `SCM_CREDENTIALS`.
        // It was accepted-and-ignored until 2026-10-08, which Chromium cannot
        // survive — its browser reads a zygote child's pid that way.
        const SOL_SOCKET: i32 = 1;
        const SO_PASSCRED: i32 = 16;
        if level == SOL_SOCKET && optname == SO_PASSCRED {
            if optlen < 4 || !validate_user_ptr(optval, 4) {
                return EINVAL;
            }
            let mut on: i32 = 0;
            if read_user_into(&mut on, optval).is_err() {
                return EFAULT;
            }
            super::unixsock::set_passcred(fd, on != 0);
        }
        return 0;
    }
    #[cfg(feature = "smoltcp")]
    {
        sys_setsockopt(fd, level, optname, optval, optlen)
    }
    #[cfg(not(feature = "smoltcp"))]
    {
        let _ = (fd, level, optname, optval, optlen);
        super::net_enetdown()
    }
}

/// A caught alarm has to reach its handler even when signal(3) installed it
/// with SA_RESTART. Keep this exception on ICMP; existing TCP/UDP waits retain
/// their restart policy. No signal state is consumed before return-to-user.
#[cfg(feature = "smoltcp")]
fn icmp_alarm_pending() -> bool {
    let tid = akuma_exec::threading::current_thread_id();
    let pending = akuma_exec::threading::pending_signals_raw(tid);
    let mask = akuma_exec::threading::thread_signal_mask();
    if pending & !mask & (1 << 13) == 0 { return false; }
    let caught = akuma_exec::process::current_process_shared().is_some_and(|p| {
        matches!(p.signal_actions.actions.lock()[13].handler, akuma_exec::process::SignalHandler::UserFn(_))
    });
    akuma_syscalls_net::icmp_alarm_interrupt(pending, mask, caught)
}

#[cfg(feature = "smoltcp")]
pub(super) fn recv_message(idx: usize, buf: &mut [u8], nonblock: bool) -> Result<(usize, socket::SocketAddrV4), i32> {
    if socket::is_icmp_socket(idx) {
        akuma_net::icmp::recv_interruptible(idx, buf, nonblock, icmp_alarm_pending)
    } else {
        socket::socket_recv_udp(idx, buf, nonblock)
    }
}
