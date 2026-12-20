//! `AF_BLUETOOTH` HCI sockets: `HCI_CHANNEL_USER` only.
//!
//! `socket(AF_BLUETOOTH, SOCK_RAW, BTPROTO_HCI)` makes an unbound socket;
//! `bind` to `{AF_BLUETOOTH, dev, HCI_CHANNEL_USER}` gives it controller `dev`
//! for its exclusive use; then every `write` is one H4 packet to the
//! controller and every `read` one H4 packet from it. That is the whole
//! surface a userspace host stack (`bt-hci-linux`, under `bt-classic-rs`)
//! needs. The decisions — the address layout, the ownership rule, the packet
//! validation — are `akuma-bt-hci`'s, host-tested there.
//!
//! The controller itself belongs to one kernel's drivers: a kernel registers a
//! [`BtOps`] at boot (the amd64 one, over its xHCI driver), and a kernel that
//! registers nothing answers `socket(AF_BLUETOOTH)` with `EAFNOSUPPORT`, as
//! before this module.
//!
//! The descriptor is `FileDescriptor::BtHci { handle, .. }`: `handle` indexes
//! the table below, which holds a reference count (an fd-table copy is a real
//! reference, through the variant's `retain`/`release`, as `DevVmix` does) and,
//! through [`Owners`], the binding. The last release hands the controller back
//! to its kernel, which resets it for the next user.
//!
//! Readiness is polled: the controller has no interrupt here, so
//! [`readable`] asks the kernel, which drains the controller's event ring
//! first. A blocked `read` and `epoll_wait` re-check at their tick.

use super::*;
use akuma_bt_hci::sock::{self, Owners, Refusal};

/// One kernel's Bluetooth controllers.
pub struct BtOps {
    /// Is controller `dev` up and ready for a user?
    pub present: fn(dev: u16) -> bool,
    /// Send one packet (type byte first, already validated); `Err` is a
    /// negated errno.
    pub send: fn(dev: u16, packet: &[u8]) -> Result<(), u64>,
    /// Take the next packet (type byte first) into `out`, polling the
    /// controller first; its length, `None` if there is none.
    pub recv: fn(dev: u16, out: &mut [u8]) -> Option<usize>,
    /// Is a packet waiting? Polls the controller.
    pub has_packet: fn(dev: u16) -> bool,
    /// The user let go: reset the controller and drop what is queued.
    pub release: fn(dev: u16),
    /// The largest ACL packet (header included) one write may carry.
    pub max_acl: fn() -> usize,
}

static OPS: akuma_primitives::OnceCopy<&'static BtOps> = akuma_primitives::OnceCopy::new();

/// Register this kernel's controllers. Boot-time, once.
pub fn register(ops: &'static BtOps) {
    OPS.set(ops);
}

/// Open HCI sockets at once, across the system.
const HANDLES: usize = 16;
/// Controllers addressable by index.
const CONTROLLERS: usize = 4;

struct Table {
    refs: [u16; HANDLES],
    owners: Owners<CONTROLLERS>,
}

static TABLE: Spinlock<Table> = Spinlock::new(Table { refs: [0; HANDLES], owners: Owners::new() });

fn retain(handle: u64) {
    if let Some(r) = TABLE.lock().refs.get_mut(handle as usize) {
        *r = r.saturating_add(1);
    }
}

fn release(handle: u64) {
    let freed = {
        let mut t = TABLE.lock();
        let Some(r) = t.refs.get_mut(handle as usize) else { return };
        *r = r.saturating_sub(1);
        if *r == 0 { t.owners.release(handle as u32) } else { None }
    };
    // Outside the table lock: a reset waits on the controller.
    if let (Some(dev), Some(ops)) = (freed, OPS.get()) {
        (ops.release)(dev);
    }
}

const fn refusal(r: Refusal) -> u64 {
    match r {
        Refusal::Invalid => EINVAL,
        Refusal::ProtocolNotSupported | Refusal::TypeNotSupported => EPROTONOSUPPORT,
        Refusal::ChannelNotSupported => EOPNOTSUPP,
        Refusal::NoDevice => ENODEV,
        Refusal::Busy => EBUSY,
    }
}

/// Is `domain` ours? Only when a kernel registered controllers.
pub(crate) fn is_bluetooth(domain: i32) -> bool {
    domain == i32::from(sock::AF_BLUETOOTH) && OPS.get().is_some()
}

/// `socket(AF_BLUETOOTH, sock_type, proto)`.
pub(crate) fn socket(sock_type: i32, proto: i32) -> u64 {
    use akuma_syscalls_linux::net::sock_flags::{SOCK_CLOEXEC, SOCK_NONBLOCK};
    let flags = (sock_type & !0xf).cast_unsigned();
    if flags & !(SOCK_CLOEXEC | SOCK_NONBLOCK) != 0 {
        return EINVAL;
    }
    if let Err(r) = sock::check_socket(sock_type & 0xf, proto) {
        return refusal(r);
    }
    let Some(proc) = akuma_exec::process::current_process_shared() else { return ESRCH };
    let handle = {
        let mut t = TABLE.lock();
        let Some(h) = t.refs.iter().position(|&r| r == 0) else { return ENFILE };
        t.refs[h] = 1;
        h as u32
    };
    let fd = proc.alloc_fd(akuma_exec::process::FileDescriptor::BtHci { handle, retain, release });
    if flags & SOCK_CLOEXEC != 0 {
        proc.set_cloexec(fd);
    }
    if flags & SOCK_NONBLOCK != 0 {
        proc.set_nonblock(fd);
    }
    u64::from(fd)
}

/// The handle of fd `fd`, if it is an HCI socket.
pub(crate) fn handle_of(fd: u32) -> Option<u32> {
    match akuma_exec::process::current_process_shared()?.get_fd(fd)? {
        akuma_exec::process::FileDescriptor::BtHci { handle, .. } => Some(handle),
        _ => None,
    }
}

/// `bind(fd, addr, len)` on an HCI socket.
pub(crate) fn bind(handle: u32, addr_ptr: UserAddr, len: usize) -> u64 {
    let Some(ops) = OPS.get() else { return EAFNOSUPPORT };
    if len < sock::SOCKADDR_HCI_LEN {
        return EINVAL;
    }
    let mut addr = [0u8; sock::SOCKADDR_HCI_LEN];
    if copy_from_user(&mut addr, addr_ptr.get()).is_err() {
        return EFAULT;
    }
    match TABLE.lock().owners.bind(handle, &addr, ops.present) {
        Ok(_) => 0,
        Err(r) => refusal(r),
    }
}

fn bound(handle: u32) -> Option<(u16, &'static BtOps)> {
    let dev = TABLE.lock().owners.bound_to(handle)?;
    Some((dev, OPS.get()?))
}

/// `read` on an HCI socket: one packet, type byte first; a short buffer
/// truncates it, as a datagram read does.
pub(crate) fn read(handle: u32, buf_ptr: UserAddr, count: usize, nonblock: bool) -> u64 {
    let Some((dev, ops)) = bound(handle) else { return ENOTCONN };
    let mut pkt = [0u8; akuma_bt_hci::queue::MAX_RECORD];
    loop {
        if let Some(n) = (ops.recv)(dev, &mut pkt) {
            let n = n.min(count);
            if copy_to_user(buf_ptr.get(), &pkt[..n]).is_err() {
                return EFAULT;
            }
            return n as u64;
        }
        if nonblock {
            return EAGAIN;
        }
        if akuma_exec::process::should_interrupt_blocking_syscall() {
            return EINTR;
        }
        // No interrupt wakes this; the controller is polled each lap.
        let now = akuma_primitives::clock::uptime_us();
        akuma_exec::threading::schedule_blocking(now + 1_000);
    }
}

/// `write` on an HCI socket: exactly one packet, type byte first.
pub(crate) fn write(handle: u32, buf_ptr: UserAddr, count: usize) -> u64 {
    let Some((dev, ops)) = bound(handle) else { return ENOTCONN };
    let mut pkt = [0u8; akuma_bt_hci::queue::MAX_RECORD];
    let Some(dst) = pkt.get_mut(..count) else { return EMSGSIZE };
    if copy_from_user(dst, buf_ptr.get()).is_err() {
        return EFAULT;
    }
    match akuma_bt_hci::h4::classify(dst, (ops.max_acl)()) {
        Ok(_) => {}
        Err(akuma_bt_hci::h4::WriteError::TooLong) => return EMSGSIZE,
        Err(akuma_bt_hci::h4::WriteError::Unsupported) => return EOPNOTSUPP,
        Err(_) => return EINVAL,
    }
    match (ops.send)(dev, dst) {
        Ok(()) => count as u64,
        Err(e) => e,
    }
}

/// Readiness: a packet waiting. An unbound socket never reads.
pub(crate) fn readable(handle: u32) -> bool {
    bound(handle).is_some_and(|(dev, ops)| (ops.has_packet)(dev))
}

/// `getsockname` on an HCI socket.
pub(crate) fn sockname(handle: u32) -> [u8; sock::SOCKADDR_HCI_LEN] {
    let dev = TABLE.lock().owners.bound_to(handle);
    sock::SockaddrHci {
        family: sock::AF_BLUETOOTH,
        dev: dev.unwrap_or(0),
        channel: if dev.is_some() { sock::CHANNEL_USER } else { 0 },
    }
    .to_bytes()
}
