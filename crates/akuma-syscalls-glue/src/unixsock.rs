//! Kernel half of AF_UNIX: the one table, and the syscall bodies.
//!
//! The decisions live in [`akuma_net_unix`], which is a pure state machine
//! with no kernel dependencies and 88 host tests. This module is the thin,
//! deliberately boring layer around it: it owns the single global
//! [`UnixTable`], copies addresses in and out of userspace, creates and wires
//! the kernel pipes that carry the bytes, and parks/wakes threads.
//!
//! Nothing here decides an errno on its own. If a rule needs asserting, it
//! belongs in `akuma_net_unix` where `cargo test` can reach it — that split is
//! the point of the whole design (`docs/archive/UNIX_SOCKET_IMPROVEMENTS.md`
//! §3.1), and code drifting back into this file is the way it erodes.
//!
//! # The BKL
//!
//! Every function here runs **under** the Big Kernel Lock, and every AF_UNIX
//! path in `net.rs` is handled *before* `NetBklGuard::new()` drops it. That is
//! not an oversight to be optimised later:
//!
//! - The pipe layer (`src/syscall/pipe.rs`) was never audited for the BKL-free
//!   window. The `no-bkl-network` carve-out is justified specifically by
//!   `akuma_net::socket::SOCKET_TABLE` and `smoltcp_net::NETWORK` carrying
//!   their own fine-grained locks; `PIPES` is not in that argument.
//! - [`UNIX_TABLE`] is a plain `Spinlock` with no `PreemptGuard`. Held across a
//!   context switch under real SMP it is an AB-BA wedge waiting to happen.
//!
//! Earning a BKL-free window here means giving both of those the
//! `PreemptGuard` treatment first. Until then, code added to this module must
//! stay on the BKL-held side of the guard, or it will work at `SMP=1` and
//! produce the `[BKL] stuck` class under load
//! (`docs/archive/BKL_VFS_CARVE_OUT.md` §8).
//!
//! # Allocations
//!
//! The budget per syscall, because "one more `Vec`" is how a socket path gets
//! slow without anyone noticing:
//!
//! | path | heap allocations |
//! |---|---|
//! | `send`/`recv`/`sendmsg`/`recvmsg` | **one** bounce buffer, via [`alloc_net_bounce`](super::net::alloc_net_bounce) |
//! | plain `SOCK_STREAM` write | none beyond that bounce — see `UnixTable::commit_write` |
//! | framed write | that bounce, plus one `VecDeque` growth amortised over the channel's life |
//! | `bind`/`connect` | one small `Vec` for the name (it is stored) |
//! | `accept` | one, and only if the caller passed a non-NULL address |
//! | `close`, `shutdown`, `listen`, `getsockname`, `getpeername`, `getsockopt` | none |
//! | readiness (`poll`/`select`/`epoll`) | none |
//!
//! The bounce is structural, not laziness: `copy_from_user` needs a kernel
//! destination, and copying user memory *inside* the `PIPES` lock (IRQs masked)
//! would fault on a lazily-mapped page with the lock held — the same shape as
//! the OOM-inside-the-pipe-lock wedge in `pipe.rs`'s `PIPE_CAPACITY` docs. The
//! byte count is identical to what the pre-table path allocated (`sys_write`
//! and `sys_read` each made one), and it is now *fallible*: those two used
//! `alloc::vec![0u8; n]`, which on a fragmented heap is `handle_alloc_error` →
//! `brk #1` → the whole kernel dies.
//!
//! Three allocations that were in the first version of this module and are not
//! here now, recorded so they do not come back: a second bounce inside
//! `unix_recv` (it reads straight into the caller's buffer, and drains a
//! truncated record's tail through a 256-byte stack buffer); a `Vec` in
//! [`read_sockaddr`] for a 110-byte struct; and a `Record` per plain stream
//! write.
//!
//! # Blocking
//!
//! `UNIX_TABLE` is **never** held across a block. Each blocking syscall is a
//! loop: take the lock, decide, drop the lock, park, retake. The pipe layer's
//! `pipe_check_set_reader`/`pipe_check_set_writer` close the TOCTOU window on
//! the data paths; [`accept_wait_slot`] does the same job for the accept queue.

use super::*;
use akuma_exec::process::FileDescriptor;
use akuma_exec::threading::{WakeHandle, wake_by_handle, wake_handle_for_thread};
use akuma_net::socket::libc_errno;
use akuma_net_unix::{
    self as unix, ConnectOutcome, Pending, SOCKADDR_UN_LEN, SockAddrUn, SockState, SockType,
    Ucred, UnixAddress, UnixName, UnixTable, plan_read, plan_write,
};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

/// The one AF_UNIX table.
///
/// A `Spinlock`, not a `PreemptGuard`-wrapped one — see the module docs' BKL
/// section for what that constrains.
static UNIX_TABLE: akuma_irq_lock::IrqSpinlock<Option<UnixTable>> = akuma_irq_lock::IrqSpinlock::new(None);

/// Threads parked in `accept(2)`, keyed by listener socket id.
///
/// Separate from the pipe pollers because a listener has no pipes: its
/// readiness is "the backlog is non-empty", which nothing in `pipe.rs` can
/// observe. Keyed by tid for dedup, holding the [`WakeHandle`] minted at
/// registration so an entry that outlives its thread wakes nobody rather than
/// the slot's next occupant — the same tid-recycling hazard `pipe.rs` documents
/// on its own poller map.
static ACCEPT_WAITERS: akuma_irq_lock::IrqSpinlock<BTreeMap<u32, BTreeMap<usize, WakeHandle>>> =
    akuma_irq_lock::IrqSpinlock::new(BTreeMap::new());

/// Run `f` with the table, creating it on first use.
///
/// Lazily initialised rather than a `const` `UnixTable::new()` because the
/// table holds `BTreeMap`s, which need the allocator — and this module can be
/// reached before anything guarantees the heap is up on every path.
fn with_table<R>(f: impl FnOnce(&mut UnixTable) -> R) -> R {
    {
        let mut guard = UNIX_TABLE.lock();
        let table = guard.get_or_insert_with(UnixTable::new);
        f(table)
    }
}

// ============================================================================
// fd helpers
// ============================================================================

/// The `(rx, tx, sock)` triple behind an fd, if it is a unix socket.
fn fd_parts(fd: u32) -> Option<(u32, u32, u32)> {
    let proc = akuma_exec::process::current_process_shared()?;
    match proc.get_fd(fd) {
        Some(FileDescriptor::UnixSocket { rx, tx, sock }) => Some((rx, tx, sock)),
        _ => None,
    }
}

/// Live AF_UNIX table entries and `SCM_RIGHTS` descriptors in flight, for
/// `/proc/health`.
#[must_use]
pub fn unix_live_counts() -> (usize, usize) {
    (with_table(|t| t.len()), with_in_flight(|m| m.len()))
}

/// `ioctl(fd, FIONREAD)` on a unix socket: `None` if `fd` is not one. A
/// pre-table pipe pair (`sock == 0`) is a byte stream.
#[must_use]
pub fn unix_bytes_readable(fd: u32) -> Option<usize> {
    let (rx, _, sock) = fd_parts(fd)?;
    if rx == 0 {
        return Some(0);
    }
    let buffered = super::pipe::pipe_bytes_available(rx);
    let ty = if sock == 0 { None } else { with_table(|t| t.get(sock).map(|s| s.ty)) };
    Some(ty.map_or(buffered, |ty| {
        akuma_net_unix::bytes_readable(ty, buffered, with_table(|t| t.front_record(rx)))
    }))
}

/// The table id behind an fd.
///
/// `None` covers two different situations that must not be conflated by the
/// caller: the fd is not a unix socket at all (→ `ENOTSOCK`/`EBADF`), or it is
/// one of the pre-table pipe pairs with `sock == 0` (→ fall back to the raw
/// pipe behaviour, see `FileDescriptor::UnixSocket`'s docs). Callers that only
/// need "is there a table entry" use this; callers that must tell the two apart
/// use [`fd_parts`].
fn fd_sock(fd: u32) -> Option<u32> {
    match fd_parts(fd) {
        Some((_, _, sock)) if sock != 0 => Some(sock),
        _ => None,
    }
}

/// Credentials of the calling process, for [`Ucred`] capture at connect time.
///
/// **`uid`/`gid` are 0 for every process, because this kernel has no per-process
/// uid.** `getuid`/`geteuid` hardcode 0 (`src/syscall/mod.rs`), so there is no
/// truthful value to report. `pid` is real.
///
/// This is a stated limitation, not a stub to be quietly relied on: a daemon
/// that authorises clients by `SO_PEERCRED.uid` will see 0 for everyone and
/// therefore trust everyone. Anything security-relevant must not gate on the
/// uid until per-process credentials exist; the `pid` is usable for
/// identification. Left as a real capture path so that adding real uids is a
/// one-line change here rather than a redesign.
///
/// `pid` is the **thread group** (`tgid`), which is what Linux reports in both
/// `SO_PEERCRED` and `SCM_CREDENTIALS`. It read `p.pid` until 2026-10-08,
/// which for a non-main thread is that thread's own id.
fn current_creds() -> Ucred {
    akuma_exec::process::current_process_shared().map_or_else(Ucred::default, |p| Ucred {
        pid: p.tgid,
        uid: 0,
        gid: 0,
    })
}

/// Copy a `sockaddr_un` in from userspace and decode it.
///
/// `addrlen` is taken from the caller and used as the delimiter, which is what
/// makes abstract names work at all — but it is also a userspace-controlled
/// length, so it is clamped to `sizeof(sockaddr_un)` before anything reads it.
fn read_sockaddr(addr_ptr: UserAddr, addrlen: usize) -> Result<UnixName, Errno> {
    let addr_ptr = addr_ptr.get();
    if addrlen < 2 {
        return Err(Errno::EINVAL);
    }
    let len = addrlen.min(SOCKADDR_UN_LEN);
    if !validate_user_ptr(addr_ptr, len) {
        return Err(Errno::EFAULT);
    }
    // Stack, not heap: `sockaddr_un` is 110 bytes and `addrlen` is already
    // clamped to it above, so there is nothing here the heap is needed for.
    // Every bind and every connect goes through this function.
    let mut raw = [0u8; SOCKADDR_UN_LEN];
    if copy_from_user(&mut raw[..len], addr_ptr).is_err() {
        return Err(Errno::EFAULT);
    }
    SockAddrUn::decode(&raw[..len]).map_err(Errno::new)
}

/// Write a name back out as `sockaddr_un` + `addrlen`, truncating to the
/// caller's buffer the way `getsockname(2)` specifies: the *untruncated*
/// length is what gets reported, so a caller with a short buffer can tell.
fn write_sockaddr(name: &UnixName, addr_ptr: UserAddr, addrlen_ptr: UserAddr) -> u64 {
    let addr_ptr = addr_ptr.get();
    let addrlen_ptr = addrlen_ptr.get();
    if addr_ptr == 0 || addrlen_ptr == 0 {
        return 0;
    }
    let mut cap: u32 = 0;
    if read_user_into(&mut cap, addrlen_ptr).is_err() {
        return EFAULT;
    }
    let sa = SockAddrUn::encode(name);
    let full = sa.len;
    let n = full.min(cap as usize);
    if n > 0 {
        if !validate_user_ptr(addr_ptr, n) {
            return EFAULT;
        }
        if copy_to_user(addr_ptr, &sa.as_slice()[..n]).is_err() {
            return EFAULT;
        }
    }
    // Linux reports the length the address *would* have needed.
    if write_user_val(addrlen_ptr, &(full as u32)).is_err() {
        return EFAULT;
    }
    0
}

// ============================================================================
// Teardown — the callbacks akuma-exec's fd table drives
// ============================================================================

/// Release one reference to a table entry; tear it down at zero.
///
/// Registered as `ExecRuntime::unix_sock_close`, so it runs from every path
/// that drops an fd: `close`, `dup2` overwrite, the `execve` cloexec sweep, and
/// process teardown.
///
/// The recursion into orphaned server endpoints is the part that matters. A
/// listener closed with N queued connections holds the only reference to N
/// server-side sockets; `UnixTable::close` hands them back precisely so they
/// can be closed here instead of leaking, and each of those may in turn have
/// its own state to release. Bounded because a server endpoint never has a
/// backlog of its own, so the recursion is one level deep.
pub fn unix_sock_close(sock: u32) {
    if sock == 0 {
        return;
    }
    // The socket's own receive queue, if this close tears it down: nobody can
    // read it again, so the descriptors queued there go now (Linux purges the
    // queue in `unix_release_sock`), not when the pipe dies.
    let (orphans, unread) = with_table(|t| {
        let rx = t.get(sock).map_or(0, |s| s.rx);
        let orphans = t.close(sock);
        let unread = if rx != 0 && t.get(sock).is_none() { t.discard_unread(rx) } else { Vec::new() };
        (orphans, unread)
    });
    scm_release(unread);
    for orphan in orphans {
        // A queued-but-never-accepted server endpoint. `connect` took the pipe
        // references its accepted fd would have owned (`accept` adopts them
        // without a clone), so it is released exactly as that fd's close would
        // be: both pipe ends, then the entry. Closing only the entry leaked two
        // pipes per unaccepted connection (FIREFOX_KIOSK_PIPE_LEAKS.md).
        let Some((rx, tx)) = with_table(|t| t.get(orphan).map(|s| (s.rx, s.tx))) else {
            continue;
        };
        akuma_exec::process::release_fd_entry(u32::MAX, FileDescriptor::UnixSocket { rx, tx, sock: orphan }, 0);
    }
    // Anything parked in accept() on this listener must be woken to discover
    // the listener is gone, or it sleeps forever on a queue nobody will fill.
    wake_accept_waiters(sock);
    {
        ACCEPT_WAITERS.lock().remove(&sock);
    };
    // An fd closed but the socket survived: what keeps it may be nothing but
    // messages queued where nobody can receive them (its own queue). That is
    // the moment it can become garbage, so collect then.
    if with_table(|t| t.get(sock).is_some()) && with_in_flight(|m| !m.is_empty()) {
        unix_gc();
    }
}

/// Free sockets that only unreceivable queued messages keep alive
/// ([`akuma_net_unix::UnixTable::collect_garbage`], Linux's `unix_gc`).
///
/// The token-to-socket map is a snapshot of [`IN_FLIGHT`] taken before the
/// table lock (the two locks are never held together). A token sent after the
/// snapshot is unknown to it and so counts as "not a socket", which only makes
/// its socket look externally referenced: the snapshot can make a pass collect
/// less, never more. Releasing a garbage token closes sockets, and that close
/// comes back here; the guard turns the nested call into a no-op, since the
/// outer pass already released everything it found.
fn unix_gc() {
    use core::sync::atomic::{AtomicBool, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.swap(true, Ordering::Acquire) {
        return;
    }
    let sockets: BTreeMap<u32, u32> = with_in_flight(|m| {
        m.iter()
            .filter_map(|(&t, fd)| match fd {
                FileDescriptor::UnixSocket { sock, .. } if *sock != 0 => Some((t, *sock)),
                _ => None,
            })
            .collect()
    });
    if !sockets.is_empty() {
        let tokens = with_table(|t| t.collect_garbage(|tok| sockets.get(&tok).copied()));
        scm_release(tokens);
    }
    RUNNING.store(false, Ordering::Release);
}

/// Take one reference. Registered as `ExecRuntime::unix_sock_clone_ref`.
pub fn unix_sock_clone_ref(sock: u32) {
    if sock == 0 {
        return;
    }
    with_table(|t| t.clone_ref(sock));
}

/// Forget a channel and close any `SCM_RIGHTS` descriptors still in flight on
/// it. Called when the pipe carrying the channel's bytes is destroyed.
///
/// The returned descriptors are the leak this exists to prevent: they are real
/// references held by unread records, and dropping the channel without
/// releasing them is a silent fd leak that nothing in userspace can observe.
/// Released after the table lock is dropped: a released descriptor can be a
/// pipe or socket whose own teardown comes back through here.
pub fn unix_channel_detach(pipe_id: u32) {
    let in_flight = with_table(|t| t.detach_channel(pipe_id));
    scm_release(in_flight);
}

// ============================================================================
// SCM_RIGHTS: descriptors in flight
// ============================================================================

/// Descriptors sent with `SCM_RIGHTS` and not yet received, by token.
///
/// A [`unix::Record`] carries tokens, not descriptors, so the pure table stays
/// ignorant of `FileDescriptor`. Each entry here holds one real reference
/// (taken with `clone_fd_refs` at send time), which is what lets the sender
/// close its fd right after `sendmsg` returns — the normal pattern — without
/// the object dying before the receiver has it. Exactly one of three things
/// ends an entry: [`scm_install`] moves it into a receiver's table, or
/// [`scm_release`] drops it (receive buffer too small, plain `recv` on a
/// message that carried fds, or the channel torn down unread).
///
/// Not collected: a socket sent over itself and never read keeps itself
/// alive, which Linux's unix GC exists to break. No caller here does that.
static IN_FLIGHT: akuma_irq_lock::IrqSpinlock<BTreeMap<u32, FileDescriptor>> = akuma_irq_lock::IrqSpinlock::new(BTreeMap::new());
static NEXT_TOKEN: AtomicU32 = AtomicU32::new(1);

fn with_in_flight<R>(f: impl FnOnce(&mut BTreeMap<u32, FileDescriptor>) -> R) -> R {
    f(&mut IN_FLIGHT.lock())
}

/// Tokens on their way into a record; released on drop.
///
/// So every path in a send that does not reach `commit_write` — `EAGAIN`,
/// `EPIPE`, a raw-pipe fallback that cannot carry descriptors — gives the
/// references back without having to remember to.
pub struct InFlight(Vec<u32>);

impl InFlight {
    #[must_use]
    pub fn none() -> Self {
        Self(Vec::new())
    }

    fn take(&mut self) -> Vec<u32> {
        core::mem::take(&mut self.0)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        scm_release(self.take());
    }
}

/// Whether a descriptor can be sent. Refused: the variants that
/// `release_fd_entry` destroys but `clone_fd_refs` does not reference
/// (`EpollFd`, `PidFd`, `ChildStdout`, `DevDsp`). Sending one would make the
/// in-flight copy a bare alias, and releasing it would close the sender's own.
fn passable(entry: &FileDescriptor) -> bool {
    !matches!(
        entry,
        FileDescriptor::EpollFd(_)
            | FileDescriptor::PidFd(_)
            | FileDescriptor::ChildStdout(_)
            | FileDescriptor::DevVmix { .. }
            | FileDescriptor::DevDsp { .. }
    )
}

/// Take a reference to each of the caller's `fds` for an `SCM_RIGHTS` send.
/// `EBADF` for a closed fd, `EINVAL` for one that cannot be passed; either
/// way the references already taken are released.
pub fn scm_take(fds: &[i32]) -> Result<InFlight, Errno> {
    let proc = akuma_exec::process::current_process_shared().ok_or(Errno::ENOSYS)?;
    let mut out = InFlight(Vec::with_capacity(fds.len()));
    for &fd in fds {
        let entry = u32::try_from(fd).ok().and_then(|fd| proc.get_fd(fd)).ok_or(Errno::EBADF)?;
        if !passable(&entry) {
            return Err(Errno::EINVAL);
        }
        akuma_exec::process::clone_fd_refs(&entry);
        let token = with_in_flight(|m| {
            let mut t = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
            while t == 0 || m.contains_key(&t) {
                t = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
            }
            m.insert(t, entry);
            t
        });
        out.0.push(token);
    }
    Ok(out)
}

/// Install received tokens as new fds in the caller's table, lowest numbers
/// first, as Linux does. Returns the fd numbers in message order.
pub fn scm_install(tokens: Vec<u32>, cloexec: bool) -> Vec<i32> {
    let Some(proc) = akuma_exec::process::current_process_shared() else {
        scm_release(tokens);
        return Vec::new();
    };
    let mut fds = Vec::with_capacity(tokens.len());
    for t in tokens {
        // The reference taken at send time moves into the table as-is.
        if let Some(entry) = with_in_flight(|m| m.remove(&t)) {
            let fd = proc.alloc_fd(entry);
            if cloexec {
                proc.set_cloexec(fd);
            }
            fds.push(fd as i32);
        }
    }
    fds
}

/// Drop in-flight descriptors that will never be received.
pub fn scm_release(tokens: Vec<u32>) {
    for t in tokens {
        // Removed under the lock, released outside it: the release can close
        // a pipe whose channel teardown comes back here.
        if let Some(entry) = with_in_flight(|m| m.remove(&t)) {
            // No table holds it, so there is no fd number and no flock holder.
            akuma_exec::process::release_fd_entry(u32::MAX, entry, 0);
        }
    }
}

// ============================================================================
// accept(2) waiters
// ============================================================================

/// Register the current thread as waiting for a connection on `listener`,
/// **atomically with** re-checking the backlog.
///
/// Returns `true` if the caller should NOT block (a connection is already
/// queued, or the listener is gone). Same shape and same reason as
/// `pipe_check_set_reader`: registering and then checking leaves a window in
/// which a `connect` lands with no waiter recorded, and the thread then sleeps
/// through its own wake-up.
fn accept_wait_slot(listener: u32, tid: usize) -> bool {
    (|| {
        let mut guard = UNIX_TABLE.lock();
        let table = guard.get_or_insert_with(UnixTable::new);
        match table.get(listener) {
            None => return true, // listener gone → don't block
            Some(s) if s.accept_ready() => return true,
            Some(s) if s.state != SockState::Listening => return true,
            Some(_) => {}
        }
        ACCEPT_WAITERS
            .lock()
            .entry(listener)
            .or_default()
            .insert(tid, wake_handle_for_thread(tid));
        false
    })()
}

/// Wake everything parked in `accept` on this listener.
fn wake_accept_waiters(listener: u32) {
    let handles: Vec<WakeHandle> = {
        let mut map = ACCEPT_WAITERS.lock();
        map.get_mut(&listener)
            .map_or_default(|w| core::mem::take(w).into_values().collect())
    };
    for h in handles {
        wake_by_handle(h);
    }
}

// ============================================================================
// socket(2) / socketpair(2)
// ============================================================================

/// Allocate a table entry and install it on a fresh fd. `socket(AF_UNIX, …)`.
///
/// Returns the fd, or a negated errno. Note there are no pipes yet: an
/// unconnected unix socket has nothing to read or write, and `rx`/`tx` stay 0
/// until `connect`/`accept` wires them.
pub fn sys_socket_unix(sock_type: i32, cloexec: bool, nonblock: bool) -> u64 {
    let Some(ty) = SockType::from_raw(sock_type & 0xFF) else {
        return EPROTOTYPE;
    };
    let Some(proc) = akuma_exec::process::current_process_shared() else {
        return ESRCH;
    };
    let creds = current_creds();
    let namespace_id = super::caller_box_and_pid().0;
    let sock = with_table(|t| {
        let sock = t.alloc(ty, creds);
        t.get_mut(sock).unwrap().namespace_id = namespace_id;
        sock
    });
    // A datagram socket gets its receive queue right away, not at `bind`.
    // Anyone who learns its name can send to it, and it must also be able to
    // receive a *reply* while still unbound — which is what a `syslog(3)`-style
    // client does. Creating the queue at bind time would silently drop those.
    let (rx, tx) = if ty == SockType::Dgram {
        let q = super::pipe::pipe_create();
        with_table(|t| t.attach_dgram_queue(sock, q));
        (q, q)
    } else {
        (0, 0)
    };
    let fd = proc.alloc_fd(FileDescriptor::UnixSocket { rx, tx, sock });
    if cloexec {
        proc.set_cloexec(fd);
    }
    if nonblock {
        proc.set_nonblock(fd);
    }
    if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
        akuma_primitives::safe_print!(96, "[unix] socket(type={}) = fd {}\n", ty.to_raw(), fd);
    }
    u64::from(fd)
}

/// Allocate the two table entries backing a `socketpair`, wire them to the
/// pipes, and hand back the ids.
///
/// Split out from `sys_socketpair` so that syscall keeps its rollback path in
/// one place, and so a pair gets real `SOCK_SEQPACKET` framing: before the
/// table existed, `socketpair(AF_UNIX, SOCK_SEQPACKET, 0)` produced a byte
/// stream that silently merged messages.
pub fn socketpair_alloc(sock_type: i32, px: u32, py: u32) -> Option<(u32, u32)> {
    let ty = SockType::from_raw(sock_type & 0xFF)?;
    let creds = current_creds();
    let namespace_id = super::caller_box_and_pid().0;
    Some(with_table(|t| {
        let a = t.alloc(ty, creds);
        let b = t.alloc(ty, creds);
        t.get_mut(a).unwrap().namespace_id = namespace_id;
        t.get_mut(b).unwrap().namespace_id = namespace_id;
        // Endpoint a reads px and writes py; the peer is mirrored.
        t.pair(a, b, px, py);
        (a, b)
    }))
}

/// Roll back a failed `socketpair`.
pub fn socketpair_rollback(a: u32, b: u32) {
    with_table(|t| {
        t.close(a);
        t.close(b);
    });
}

// ============================================================================
// bind / listen
// ============================================================================

fn socket_path(name: &[u8]) -> Result<String, Errno> {
    let path = core::str::from_utf8(name).map_err(|_| Errno::EINVAL)?;
    super::fs::resolve_path_at(akuma_syscalls_linux::flags::at::AT_FDCWD, path)
}

fn socket_destination(sock: u32, name: &UnixName) -> Result<(UnixAddress, akuma_primitives::InodePin), Errno> {
    let address = match name {
        UnixName::Unnamed => UnixAddress::Unnamed,
        UnixName::Abstract(name) => UnixAddress::Abstract {
            box_id: with_table(|t| t.get(sock).map(|s| s.namespace_id)).ok_or(Errno::EBADF)?,
            name: name.clone(),
        },
        UnixName::Path(name) => {
            let path = akuma_vfs_glue::resolve_symlinks(&socket_path(name)?);
            super::perm::check_open(&path, akuma_exec::process::open_flags::O_WRONLY)?;
            let (mount_id, pin) = akuma_vfs_glue::lookup_socket_node(&path).map_err(|e| match e {
                akuma_vfs_glue::FsError::NotAFile | akuma_vfs_glue::FsError::NotSupported => {
                    Errno::ECONNREFUSED
                }
                _ => super::fs::fs_error_to_errno(e),
            })?;
            return Ok((UnixAddress::Path { mount_id, inode: pin.inode() }, pin));
        }
    };
    Ok((address, akuma_primitives::InodePin::none()))
}

/// `bind(2)` on an AF_UNIX socket.
pub fn sys_bind(fd: u32, addr_ptr: UserAddr, addrlen: usize) -> SysResult {
    let Some(sock) = fd_sock(fd) else {
        return if fd_parts(fd).is_some() { Err(Errno::EOPNOTSUPP) } else { Err(Errno::ENOTSOCK) };
    };
    let name = read_sockaddr(addr_ptr, addrlen)?;
    let Some(path_bytes) = name.path_bytes() else {
        let (address, pin) = socket_destination(sock, &name)?;
        with_table(|t| t.bind(sock, name, address, pin)).map_err(Errno::new)?;
        return Ok(0);
    };

    let path = socket_path(path_bytes)?;
    // Follow symlinks in the parent. A symlink at the final component is an
    // existing entry, so bind fails even when the symlink is dangling.
    let (_, leaf) = akuma_vfs_glue::split_path(&path);
    if leaf.is_empty() {
        return Err(Errno::EADDRINUSE);
    }
    let parent = akuma_vfs_glue::resolve_symlinks(super::perm::parent_of(&path));
    let path = akuma_vfs_glue::resolve_path(&parent, leaf);
    super::perm::check_create(&path)?;

    with_table(|t| t.begin_path_bind(sock)).map_err(Errno::new)?;
    let binding = akuma_vfs_glue::create_socket_node(&path)
        .map(|(mount_id, pin)| {
            super::perm::own_new(&path);
            (name, UnixAddress::Path { mount_id, inode: pin.inode() }, pin)
        })
        .map_err(|e| match e {
            akuma_vfs_glue::FsError::AlreadyExists => libc_errno::EADDRINUSE,
            _ => super::fs::fs_error_to_errno(e).code(),
        });
    let result = with_table(|t| t.finish_path_bind(sock, binding));
    unix_sock_close(sock);
    result.map(|()| 0).map_err(Errno::new)
}

/// `listen(2)`.
pub fn sys_listen(fd: u32, backlog: i32) -> u64 {
    let Some(sock) = fd_sock(fd) else {
        return if fd_parts(fd).is_some() { EOPNOTSUPP } else { ENOTSOCK };
    };
    match with_table(|t| t.listen(sock, backlog)) {
        Ok(()) => {
            if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                akuma_primitives::safe_print!(96, "[unix] listen(fd={}, backlog={})\n", fd, backlog);
            }
            0
        }
        Err(e) => neg_errno(e),
    }
}

// ============================================================================
// connect / accept
// ============================================================================

/// `connect(2)`.
///
/// On success the client's endpoint is fully usable **before** the server calls
/// `accept`: the two pipes are created here and both endpoints wired, so a
/// client may write its request immediately and have it buffered. Linux behaves
/// this way and clients rely on it — deferring the wiring to `accept` would
/// lose every byte written in between.
pub fn sys_connect(fd: u32, addr_ptr: UserAddr, addrlen: usize) -> SysResult {
    let addr_ptr = addr_ptr.get();
    let Some(sock) = fd_sock(fd) else {
        return if fd_parts(fd).is_some() { Err(Errno::EOPNOTSUPP) } else { Err(Errno::ENOTSOCK) };
    };
    let name = read_sockaddr(UserAddr::new(addr_ptr), addrlen)?;
    let creds = current_creds();
    let nonblock = super::net::fd_is_nonblock(fd);

    loop {
        let outcome = {
            let (address, _pin) = socket_destination(sock, &name)?;
            with_table(|t| t.connect(sock, &address, creds))
        };
        match outcome {
            Ok(ConnectOutcome::DgramPeerSet { .. }) => {
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                    akuma_primitives::safe_print!(96, "[unix] connect(fd={}) dgram peer set\n", fd);
                }
                return Ok(0);
            }
            Ok(ConnectOutcome::Queued { listener, server_sock }) => {
                // Create the channel now so the client can write before the
                // server accepts. `px` carries client -> server, `py` the
                // reverse.
                let px = super::pipe::pipe_create();
                let py = super::pipe::pipe_create();
                with_table(|t| {
                    t.attach_channel(px);
                    t.attach_channel(py);
                    if let Some(s) = t.get_mut(sock) {
                        s.rx = py;
                        s.tx = px;
                    }
                    if let Some(s) = t.get_mut(server_sock) {
                        s.rx = px;
                        s.tx = py;
                    }
                });
                // The fd was installed by `socket()` with no pipes; now that
                // `connect` has wired them, update the descriptor in place.
                // `update_fd` rather than `set_fd` so a concurrent close on a
                // shared fd table cannot be raced into re-creating the entry.
                if let Some(proc) = akuma_exec::process::current_process_shared() {
                    proc.update_fd(fd, |e| {
                        if let FileDescriptor::UnixSocket { rx, tx, .. } = e {
                            *rx = py;
                            *tx = px;
                        }
                    });
                }
                wake_accept_waiters(listener);
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                    akuma_primitives::safe_print!(96, "[unix] connect(fd={}) queued\n", fd);
                }
                return Ok(0);
            }
            // A full backlog is transient: a blocking client waits for the
            // server to catch up rather than failing a live service.
            Err(e) if e == libc_errno::EAGAIN && !nonblock => {
                akuma_exec::threading::schedule_blocking(10_000);
            }
            Err(e) => return Err(Errno::new(e)),
        }
    }
}

/// `accept(2)` / `accept4(2)`.
///
/// Blocking is a check-register-park loop with the table lock dropped across
/// the park ([`accept_wait_slot`]); holding it would wedge every other core's
/// AF_UNIX traffic for the duration of an idle server's wait.
pub fn sys_accept(fd: u32, addr_ptr: UserAddr, addrlen_ptr: UserAddr, flags: u32) -> u64 {
    let addr_ptr = addr_ptr.get();
    let addrlen_ptr = addrlen_ptr.get();
    let Some(listener) = fd_sock(fd) else {
        return if fd_parts(fd).is_some() { EOPNOTSUPP } else { ENOTSOCK };
    };
    let nonblock_fd = super::net::fd_is_nonblock(fd);
    // accept4's SOCK_NONBLOCK/SOCK_CLOEXEC apply to the NEW fd, and are
    // independent of the listener's own O_NONBLOCK — which governs whether
    // this call blocks. Conflating them is a classic accept4 bug: a
    // non-blocking listener would hand out blocking connections, or a blocking
    // listener would refuse to wait.
    let new_cloexec = flags & 0x8_0000 != 0;
    let new_nonblock = flags & 0x800 != 0;

    let pending: Pending = loop {
        match with_table(|t| t.accept(listener)) {
            Ok(p) => break p,
            Err(e) if e == libc_errno::EAGAIN => {
                if nonblock_fd {
                    return EAGAIN;
                }
                // **Every untimed park in this file asks this first** (2026-10-09).
                // A pended signal wakes the parked thread (`pend_signal_for_thread`
                // → `wake`), but a loop that re-checks only its own condition
                // parks again and never reaches the syscall return where the
                // signal is acted on. On AArch64 `kill_thread_group`'s 2 s
                // grace-expiry hard kill hid that for this family; amd64 has no
                // hard kill (`docs/archive/AKUMA_AMD64_SIGKILL_NATIVE_PATH.md`),
                // and `killtree`'s AF_UNIX worker was the one thread per process
                // that survived a `kill -9` (`DRAIN INCOMPLETE: 1 thread(s)`).
                // `EINTR` here is what every other blocking family returns.
                if akuma_exec::process::should_interrupt_blocking_syscall() {
                    return EINTR;
                }
                let tid = akuma_exec::threading::current_thread_id();
                if !accept_wait_slot(listener, tid) {
                    akuma_exec::threading::park_indefinitely();
                }
                // The listener may have been closed while we were parked.
                if with_table(|t| t.get(listener).is_none()) {
                    return EINVAL;
                }
            }
            Err(e) => return neg_errno(e),
        }
    };

    let Some(proc) = akuma_exec::process::current_process_shared() else {
        return ESRCH;
    };
    // The peer name is only cloned when the caller actually asked for an
    // address. Most servers pass NULL, and cloning a `UnixName` heap-allocates.
    let want_addr = addr_ptr != 0 && addrlen_ptr != 0;
    let (rx, tx, peer_name) = with_table(|t| {
        t.get(pending.server_sock)
            .map_or((0, 0, UnixName::Unnamed), |s| {
                let name = if want_addr { s.peer_name.clone() } else { UnixName::Unnamed };
                (s.rx, s.tx, name)
            })
    });
    let new_fd = proc.alloc_fd(FileDescriptor::UnixSocket {
        rx,
        tx,
        sock: pending.server_sock,
    });
    if new_cloexec {
        proc.set_cloexec(new_fd);
    }
    if new_nonblock {
        proc.set_nonblock(new_fd);
    }
    if want_addr {
        let r = write_sockaddr(&peer_name, UserAddr::new(addr_ptr), UserAddr::new(addrlen_ptr));
        if r != 0 {
            // The fd is already installed; tearing it down here would race a
            // concurrent dup. Report the fault and leave the connection —
            // Linux also keeps the accepted fd on an addr copy-out failure.
            akuma_primitives::safe_print!(96, "[unix] accept: addr copyout failed\n");
        }
    }
    if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
        akuma_primitives::safe_print!(96, "[unix] accept(fd={}) = fd {}\n", fd, new_fd);
    }
    u64::from(new_fd)
}

// ============================================================================
// getsockname / getpeername
// ============================================================================

/// `getsockname(2)`. An unbound socket — including every `socketpair`
/// endpoint — reports `addrlen == 2` and no path, which is what Linux reports
/// and what the pre-table code answered `EBADF` to.
pub fn sys_getsockname(fd: u32, addr_ptr: UserAddr, addrlen_ptr: UserAddr) -> u64 {
    let addr_ptr = addr_ptr.get();
    let addrlen_ptr = addrlen_ptr.get();
    let Some((_, _, sock)) = fd_parts(fd) else {
        return ENOTSOCK;
    };
    let name = if sock == 0 {
        UnixName::Unnamed
    } else {
        with_table(|t| t.get(sock).map_or(UnixName::Unnamed, |s| s.name.clone()))
    };
    write_sockaddr(&name, UserAddr::new(addr_ptr), UserAddr::new(addrlen_ptr))
}

/// `getpeername(2)`. `ENOTCONN` for a socket with no peer — a distinction a
/// client uses to tell "not connected yet" from "connected to an unnamed peer".
pub fn sys_getpeername(fd: u32, addr_ptr: UserAddr, addrlen_ptr: UserAddr) -> u64 {
    let addr_ptr = addr_ptr.get();
    let addrlen_ptr = addrlen_ptr.get();
    let Some((_, _, sock)) = fd_parts(fd) else {
        return ENOTSOCK;
    };
    if sock == 0 {
        // A pre-table socketpair endpoint: connected, peer unnamed.
        return write_sockaddr(&UnixName::Unnamed, UserAddr::new(addr_ptr), UserAddr::new(addrlen_ptr));
    }
    let Some((state, name)) =
        with_table(|t| t.get(sock).map(|s| (s.state, s.peer_name.clone())))
    else {
        return EBADF;
    };
    if state != SockState::Connected {
        return ENOTCONN;
    }
    write_sockaddr(&name, UserAddr::new(addr_ptr), UserAddr::new(addrlen_ptr))
}

// ============================================================================
// shutdown / getsockopt
// ============================================================================

/// `shutdown(2)` on a unix socket.
///
/// Was a `return 0` stub for every non-AF_INET fd, which made `SHUT_WR` a lie:
/// the peer never saw EOF, so a protocol that ends a request by half-closing
/// hung until something else timed it out. That cost 5 s per nginx request on
/// the AF_INET side before the same stub was fixed there
/// (`akuma_net::socket::socket_shutdown`).
///
/// `SHUT_WR` closes this endpoint's write end of the `tx` pipe, which is what
/// actually delivers the EOF; the recorded [`unix::Shutdown`] state is what
/// makes the *local* side report it consistently through `read` and the
/// readiness syscalls.
pub fn sys_shutdown(fd: u32, how: i32) -> u64 {
    let Some((rx, tx, sock)) = fd_parts(fd) else {
        // Non-socket fds keep the old permissive success: nothing in the tree
        // half-closes a pipe, and failing them now would be a new error where
        // there has never been one.
        return 0;
    };
    let mut state = unix::Shutdown::default();
    if let Err(e) = state.apply(how) {
        return neg_errno(e);
    }
    if sock != 0 {
        let applied = with_table(|t| {
            t.get_mut(sock).map(|s| {
                let _ = s.shutdown.apply(how);
                s.shutdown
            })
        });
        if applied.is_none() {
            return EBADF;
        }
    }
    // The half-close only becomes visible to the peer when the pipe's write end
    // goes away — the state above is bookkeeping, this is the wire effect.
    if state.wr && tx != 0 {
        super::pipe::pipe_close_write(tx);
    }
    // `SHUT_RD` changes nothing in the pipe, so nothing in the pipe wakes a thread already parked in `recv` on it,
    // and that thread must now see EOF. Firefox stops its `SandboxReporter` thread exactly this way and then joins
    // it; without the wake the join hung shutdown (`docs/archive/FIREFOX_PIPE2_NONBLOCK.md`). The flag is set
    // above, before the wake, and the receive loop re-reads it after registering, so a shutdown landing between
    // its check and its park is seen either way.
    if state.rd && rx != 0 {
        super::pipe::pipe_wake_all(rx);
    }
    0
}

/// The `SO_TYPE` answer for a unix fd.
///
/// `sys_getsockopt` previously answered a hardcoded `1` (`SOCK_STREAM`) for
/// every non-AF_INET fd, so a `SOCK_SEQPACKET` or `SOCK_DGRAM` socket
/// misreported its own type — and a client that picks its framing off the
/// answer then reads the stream wrong.
pub fn sock_type_of(fd: u32) -> Option<i32> {
    let sock = fd_sock(fd)?;
    with_table(|t| t.get(sock).map(|s| s.ty.to_raw()))
}

/// The `SO_PEERCRED` answer: the peer's pid/uid/gid as captured at connect
/// time. See [`Ucred`] for why connect-time and not send-time.
pub fn peer_cred_of(fd: u32) -> Option<Ucred> {
    let sock = fd_sock(fd)?;
    with_table(|t| t.get(sock).map(|s| s.peer_creds))
}

/// `setsockopt(SO_PASSCRED)`. `false` when `fd` has no table entry.
pub fn set_passcred(fd: u32, on: bool) -> bool {
    let Some(sock) = fd_sock(fd) else { return false };
    with_table(|t| t.get_mut(sock).map(|s| s.passcred = on).is_some())
}

/// `getsockopt(SO_PASSCRED)`.
pub fn passcred_of(fd: u32) -> Option<bool> {
    let sock = fd_sock(fd)?;
    with_table(|t| t.get(sock).map(|s| s.passcred))
}

/// The credentials a connected send from `sock` attaches to its record:
/// always for a framed type (the record exists anyway), and for a stream only
/// when this end or its peer has `SO_PASSCRED` — Linux's `unix_maybe_add_creds`
/// — so the plain stream path stays allocation-free.
fn send_creds(sock: u32) -> Option<Ucred> {
    let wanted = with_table(|t| {
        t.get(sock).is_some_and(|s| {
            s.ty.is_framed()
                || s.passcred
                || s.peer.and_then(|p| t.get(p)).is_some_and(|p| p.passcred)
        })
    });
    wanted.then(current_creds)
}

// ============================================================================
// Readiness
// ============================================================================

/// Whether an `accept` on this fd would succeed right now, and register the
/// caller for a wake-up if not.
///
/// This is the one genuinely new readiness predicate AF_UNIX adds, and it has
/// to report identically through `poll`, `select` and `epoll`. The AF_INET side
/// of that same contract is what the `_exceptfds_ptr` bug violated — `poll`
/// said `CONNECTED` and `select` said `HARDFAIL` for one socket at one moment
/// (`docs/archive/CARGO_CANNOT_REACH_CRATES_IO.md` §3) — which is why the
/// probe checks all four readiness syscalls rather than one.
pub fn listener_ready(fd: u32, tid: Option<usize>) -> Option<bool> {
    let sock = fd_sock(fd)?;
    let ready = with_table(|t| {
        let s = t.get(sock)?;
        if s.state != SockState::Listening {
            return None;
        }
        Some(s.accept_ready())
    })?;
    if !ready && let Some(tid) = tid {
        {
            ACCEPT_WAITERS
                .lock()
                .entry(sock)
                .or_default()
                .insert(tid, wake_handle_for_thread(tid));
        };
    }
    Some(ready)
}

// ============================================================================
// Framed send/receive
// ============================================================================

/// Send `data` on a unix socket, preserving message boundaries for the framed
/// types.
///
/// The ordering here is the bytes/boundaries sync rule from
/// [`akuma_net_unix`]: [`plan_write`] decides, the pipe takes the bytes, and
/// only then is the boundary recorded. Recording first and writing second would
/// leave a boundary behind for bytes a failed `pipe_write` never accepted, and
/// every subsequent record on that channel would be wrong by the shortfall.
pub fn unix_send(fd: u32, data: &[u8], dontwait: bool) -> u64 {
    unix_send_anc(fd, data, dontwait, InFlight::none())
}

/// [`unix_send`] carrying `SCM_RIGHTS` descriptors. They ride on the record
/// for the bytes this call writes; on any path that writes nothing, `anc`'s
/// drop releases them.
pub fn unix_send_anc(fd: u32, data: &[u8], dontwait: bool, mut anc: InFlight) -> u64 {
    let Some((_, tx, sock)) = fd_parts(fd) else {
        return ENOTSOCK;
    };
    if tx == 0 {
        return ENOTCONN;
    }
    // No table entry (a pre-table rump sysproxy channel): raw pipe write, the
    // behaviour that path has always had.
    let Some(sock) = (sock != 0).then_some(sock) else {
        let r = pipe_write_bytes(tx, data, dontwait || super::net::fd_is_nonblock(fd));
        // A short write or `EAGAIN` re-arms `EPOLLOUT`, as `sys_write`'s pipe arm does.
        if r == EAGAIN || (r as usize) < data.len() {
            super::poll::epoll_on_fd_write_blocked(fd);
        }
        return r;
    };

    let (ty, wr_shut) = match with_table(|t| t.get(sock).map(|s| (s.ty, s.shutdown.wr))) {
        Some(v) => v,
        None => return EBADF,
    };
    // A datagram socket's `tx` is its OWN receive queue, not a send path (see
    // `UnixTable::attach_dgram_queue`) — writing through it here would deliver
    // the caller's message back to itself. Route to the recorded peer instead.
    if ty == SockType::Dgram {
        return unix_sendto_anc(fd, data, None, dontwait, anc);
    }
    if wr_shut {
        // Linux also raises SIGPIPE here; `pipe_write` does that for the
        // broken-pipe case, and a local SHUT_WR is the caller's own doing, so
        // the errno alone is the honest answer.
        return EPIPE;
    }
    let nonblock = dontwait || super::net::fd_is_nonblock(fd);

    loop {
        let room = super::pipe::PIPE_CAPACITY
            .saturating_sub(super::pipe::pipe_bytes_available(tx));
        let sndbuf = with_table(|t| t.channel(tx).map_or(unix::DEFAULT_SNDBUF, |c| c.sndbuf));
        match plan_write(ty, data.len(), room, sndbuf) {
            Ok(plan) => {
                if plan.bytes == 0 && !plan.push_record {
                    return 0;
                }
                let written = match super::pipe::pipe_write(tx, &data[..plan.bytes]) {
                    Ok(n) => n,
                    Err(e) => return neg_errno(e),
                };
                if ty.is_framed() && written != plan.bytes {
                    // Must not happen: `plan_write` only returns Ok for a
                    // framed type when the whole message fits, and the pipe is
                    // only drained (never shrunk) by a concurrent reader. If it
                    // ever does, the channel's boundaries no longer match the
                    // pipe's bytes, so say so loudly rather than record a lie.
                    akuma_primitives::safe_print!(
                        128,
                        "[unix] FRAMING DESYNC tx={} want={} wrote={}\n",
                        tx,
                        plan.bytes,
                        written
                    );
                }
                let fds = anc.take();
                let creds = send_creds(sock);
                with_table(|t| t.commit_write_creds(tx, written, plan.push_record, fds, creds));
                // A short write is "the buffer is full" to tokio, which then waits for
                // the next `EPOLLOUT` edge without ever seeing `EAGAIN`: re-arm it
                // (`docs/archive/PIPE_EPOLLOUT_EDGE_NEVER_REARMED.md`).
                if written < data.len() {
                    super::poll::epoll_on_fd_write_blocked(fd);
                }
                return written as u64;
            }
            Err(e) if e == libc_errno::EAGAIN => {
                if nonblock {
                    super::poll::epoll_on_fd_write_blocked(fd);
                    return EAGAIN;
                }
                if akuma_exec::process::should_interrupt_blocking_syscall() {
                    return EINTR;
                }
                let tid = akuma_exec::threading::current_thread_id();
                if !super::pipe::pipe_check_set_writer(tx, tid) {
                    akuma_exec::threading::park_indefinitely();
                }
                if !super::pipe::pipe_can_write(tx) && super::pipe::pipe_hup(tx) {
                    return EPIPE;
                }
            }
            Err(e) => return neg_errno(e),
        }
    }
}

/// Send a datagram to an explicit destination name — `sendto(2)` on a
/// `SOCK_DGRAM` socket.
///
/// This is the path `/dev/log` uses, and the reason it is separate from
/// [`unix_send`]: a datagram socket has no `tx` peer to write through. The
/// destination is resolved per call, so an unconnected socket can address a
/// different name every time, and a receiver that restarts is picked up by the
/// next send rather than leaving the sender wired to a dead endpoint.
pub fn unix_sendto(fd: u32, data: &[u8], dest: Option<&UnixName>, dontwait: bool) -> u64 {
    unix_sendto_anc(fd, data, dest, dontwait, InFlight::none())
}

/// [`unix_sendto`] carrying `SCM_RIGHTS` descriptors — `sendmsg`'s path.
pub fn unix_sendto_anc(
    fd: u32,
    data: &[u8],
    dest: Option<&UnixName>,
    dontwait: bool,
    anc: InFlight,
) -> u64 {
    let Some((_, _, sock)) = fd_parts(fd) else {
        return ENOTSOCK;
    };
    // `sock == 0` is a pre-table pipe pair — box 0's rump sysproxy channel,
    // which reaches this function through `sendto`/`sendmsg` on its fd 3.
    // `unix_send` has the raw-pipe fallback for it. Returning an error here
    // instead would break the rump handshake, and the symptom would be "box 0's
    // rump stack never comes up", several layers away from anything that looks
    // like socket code.
    if sock == 0 {
        return unix_send_anc(fd, data, dontwait, anc);
    }
    let Some(ty) = with_table(|t| t.get(sock).map(|s| s.ty)) else {
        return EBADF;
    };
    if ty != SockType::Dgram {
        // A connection-oriented socket ignores any destination and sends to its
        // peer, which is what Linux does for a connected socket.
        return unix_send_anc(fd, data, dontwait, anc);
    }
    // Resolve the queue on every call. A destination that goes away between two
    // sends must fail the second one, not the first.
    let queue = match dest {
        Some(name) => {
            let (address, _pin) = match socket_destination(sock, name) {
                Ok(destination) => destination,
                Err(e) => return e.ret(),
            };
            match with_table(|t| t.resolve_dgram_dest(&address)) {
                Ok((_, q)) => q,
                Err(e) => return neg_errno(e),
            }
        }
        None => match with_table(|t| t.dgram_default_dest(sock)) {
            Ok(q) => q,
            Err(e) => return neg_errno(e),
        },
    };
    let nonblock = dontwait || super::net::fd_is_nonblock(fd);
    deliver_datagram(queue, data, nonblock, anc)
}

/// Put one whole datagram on `queue`, all-or-nothing.
///
/// A datagram is never split: [`plan_write`] refuses a partial one because
/// there is no way to record "two thirds of a message", and the next boundary
/// would then be wrong by the shortfall for the rest of the channel's life.
fn deliver_datagram(queue: u32, data: &[u8], nonblock: bool, mut anc: InFlight) -> u64 {
    loop {
        let room = super::pipe::PIPE_CAPACITY
            .saturating_sub(super::pipe::pipe_bytes_available(queue));
        let sndbuf = with_table(|t| t.channel(queue).map_or(unix::DEFAULT_SNDBUF, |c| c.sndbuf));
        match plan_write(SockType::Dgram, data.len(), room, sndbuf) {
            Ok(plan) => {
                // A zero-length datagram writes nothing but is still a real,
                // deliverable message — the record is what carries it.
                let written = if plan.bytes == 0 {
                    0
                } else {
                    match super::pipe::pipe_write(queue, &data[..plan.bytes]) {
                        Ok(n) => n,
                        Err(e) => return neg_errno(e),
                    }
                };
                if written != plan.bytes {
                    akuma_primitives::safe_print!(
                        128,
                        "[unix] DGRAM DESYNC queue={} want={} wrote={}\n",
                        queue,
                        plan.bytes,
                        written
                    );
                }
                let fds = anc.take();
                // A datagram always has a record, so its sender always rides
                // along; see [`send_creds`].
                let creds = Some(current_creds());
                with_table(|t| t.commit_write_creds(queue, written, true, fds, creds));
                return plan.bytes as u64;
            }
            Err(e) if e == libc_errno::EAGAIN => {
                if nonblock {
                    return EAGAIN;
                }
                if akuma_exec::process::should_interrupt_blocking_syscall() {
                    return EINTR;
                }
                let tid = akuma_exec::threading::current_thread_id();
                if !super::pipe::pipe_check_set_writer(queue, tid) {
                    akuma_exec::threading::park_indefinitely();
                }
            }
            Err(e) => return neg_errno(e),
        }
    }
}

/// Decode a `sendto` destination address, if the caller supplied one.
///
/// `Ok(None)` means "no destination given", which for a connected socket is
/// normal and for an unconnected datagram socket becomes `EDESTADDRREQ` further
/// down — a distinction the caller must not collapse.
pub fn read_dest(addr_ptr: UserAddr, addrlen: usize) -> Result<Option<UnixName>, Errno> {
    let addr_ptr = addr_ptr.get();
    if addr_ptr == 0 || addrlen == 0 {
        return Ok(None);
    }
    read_sockaddr(UserAddr::new(addr_ptr), addrlen).map(Some)
}

/// Write to a pipe honouring `O_NONBLOCK`, for the no-table-entry path.
fn pipe_write_bytes(tx: u32, data: &[u8], nonblock: bool) -> u64 {
    if data.is_empty() {
        return 0;
    }
    loop {
        match super::pipe::pipe_write(tx, data) {
            Ok(0) => {
                if nonblock {
                    return EAGAIN;
                }
                if akuma_exec::process::should_interrupt_blocking_syscall() {
                    return EINTR;
                }
                let tid = akuma_exec::threading::current_thread_id();
                if !super::pipe::pipe_check_set_writer(tx, tid) {
                    akuma_exec::threading::park_indefinitely();
                }
            }
            Ok(n) => return n as u64,
            Err(e) => return neg_errno(e),
        }
    }
}

/// Receive into `buf`, honouring message boundaries for the framed types.
///
/// Returns `(bytes, truncated)`; `truncated` is what sets `MSG_TRUNC` in a
/// `recvmsg` reply. A negated errno is returned in the first element with the
/// high bit set, so callers check `(n as i64) < 0` as usual.
pub fn unix_recv(fd: u32, buf: &mut [u8], dontwait: bool, peek: bool) -> (u64, bool) {
    let (n, truncated, anc, _creds) = unix_recv_anc(fd, buf, dontwait, peek);
    // A plain receive has nowhere to put descriptors; Linux closes them.
    scm_release(anc);
    (n, truncated)
}

/// [`unix_recv`] plus the message's ancillary data, for `recvmsg`.
///
/// Returns the `SCM_RIGHTS` tokens of the message(s) it consumed, for
/// `recvmsg` to install, and — when this socket has `SO_PASSCRED` — the
/// sender's credentials for `SCM_CREDENTIALS`. The caller owns the tokens:
/// install or release, never drop.
pub fn unix_recv_anc(fd: u32, buf: &mut [u8], dontwait: bool, peek: bool) -> (u64, bool, Vec<u32>, Option<Ucred>) {
    let Some((rx, _, sock)) = fd_parts(fd) else {
        return (ENOTSOCK, false, Vec::new(), None);
    };
    if rx == 0 {
        return (ENOTCONN, false, Vec::new(), None);
    }
    let Some(sock) = (sock != 0).then_some(sock) else {
        let n = pipe_read_bytes(rx, buf, dontwait || super::net::fd_is_nonblock(fd));
        return (n, false, Vec::new(), None);
    };

    let (ty, rd_shut, passcred) = match with_table(|t| t.get(sock).map(|s| (s.ty, s.shutdown.rd, s.passcred))) {
        Some(v) => v,
        None => return (EBADF, false, Vec::new(), None),
    };
    // `SHUT_RD` does **not** discard what has already arrived.
    //
    // Verified against Linux with `nettest-unix shutdown`: after
    // `shutdown(SHUT_RD)` a socket with 6 buffered bytes still returns those 6
    // bytes, and only then reads as EOF. An earlier version of this function
    // returned 0 immediately, which silently destroyed data the peer had
    // already successfully sent — the caller saw a clean EOF and never learned
    // that a complete message had been thrown away. That divergence is exactly
    // what the probe's Linux control arm exists to find, and it found it.
    //
    // So `SHUT_RD` only changes what happens when the queue is *empty*: EOF
    // instead of a block.
    let nonblock = dontwait || super::net::fd_is_nonblock(fd);

    loop {
        let avail = super::pipe::pipe_bytes_available(rx);
        let front = with_table(|t| t.front_record(rx));
        // A framed socket keys entirely off the record queue: `avail > 0` with
        // no record would mean the boundaries desynced, and reading in that
        // state is how a desync turns into corrupt data rather than a stall.
        let has_work = if ty.is_framed() { front.is_some() } else { avail > 0 };
        if has_work {
            // A stream read stops after the first descriptor-carrying message,
            // so one `recvmsg` never hands back two messages' fds together.
            let stop = if ty.is_framed() { None } else { with_table(|t| t.stream_read_limit(rx)) };
            let buflen = stop.map_or(buf.len(), |s| s.min(buf.len()));
            let plan = plan_read(ty, front, avail, buflen, peek);
            // Straight into the caller's buffer. An intermediate `Vec` here
            // would be a SECOND heap allocation per receive on top of the
            // bounce `net.rs` already made, on the hottest path this module
            // has (rustc's spawn handshake runs through it on every link).
            let (mut consumed, _eof) = if plan.take > 0 {
                super::pipe::pipe_read(rx, &mut buf[..plan.take])
            } else {
                (0, false)
            };
            let taken = consumed;
            // Drop the tail of a truncated record. A framed record is consumed
            // WHOLE (`plan_read`'s contract), and the tail must actually leave
            // the pipe or the next record boundary is off by that many bytes
            // and the channel never resynchronises. Drained through a small
            // fixed stack buffer so discarding a 64 KiB datagram costs no
            // allocation at all.
            if plan.discard > 0 {
                let mut sink = [0u8; 256];
                let mut left = plan.discard;
                while left > 0 {
                    let want = left.min(sink.len());
                    let (d, _) = super::pipe::pipe_read(rx, &mut sink[..want]);
                    if d == 0 {
                        break;
                    }
                    consumed += d;
                    left -= d;
                }
            }
            if consumed > 0 {
                super::poll::epoll_on_fd_drained(fd);
            }
            // A zero-length datagram moves no bytes but must still be consumed,
            // or the receiver re-reads the same empty record forever.
            // The sender's credentials are read *before* the record they
            // belong to is consumed. A message queued while neither end had
            // `SO_PASSCRED` reports Linux's "unknown" (pid 0, overflow ids).
            let (anc, creds) = with_table(|t| {
                let creds = passcred
                    .then(|| t.front_creds(rx).unwrap_or(akuma_net_unix::scm::UNKNOWN_CREDS));
                (t.commit_read(rx, consumed, plan.consume_record), creds)
            });
            return (taken as u64, plan.truncated, anc, creds);
        }
        // Nothing queued. EOF when the peer's write end is truly gone, or when
        // this end has been shut down for reading — "drained" and "at EOF" are
        // different answers otherwise, and folding them together is what made a
        // tokio client park forever on the AF_INET side
        // (docs/archive/SOCKET_DELAYED_FIRST_BYTE_HANG.md).
        if rd_shut || super::pipe::pipe_hup(rx) {
            return (0, false, Vec::new(), None);
        }
        if nonblock {
            return (EAGAIN, false, Vec::new(), None);
        }
        // See the accept loop: a kill lands here as a wake, not as data.
        if akuma_exec::process::should_interrupt_blocking_syscall() {
            return (EINTR, false, Vec::new(), None);
        }
        let tid = akuma_exec::threading::current_thread_id();
        if !super::pipe::pipe_check_set_reader(rx, tid) {
            // Registered: a `shutdown(SHUT_RD)` from here on wakes this thread. One that landed before the
            // registration is caught by this re-read instead.
            if with_table(|t| t.get(sock).is_some_and(|s| s.shutdown.rd)) {
                return (0, false, Vec::new(), None);
            }
            akuma_exec::threading::park_indefinitely();
        }
    }
}

/// Read from a pipe honouring `O_NONBLOCK`, for the no-table-entry path.
fn pipe_read_bytes(rx: u32, buf: &mut [u8], nonblock: bool) -> u64 {
    if buf.is_empty() {
        return 0;
    }
    loop {
        let (n, eof) = super::pipe::pipe_read(rx, buf);
        if n > 0 {
            super::poll::epoll_on_fd_drained(0);
            return n as u64;
        }
        if eof {
            return 0;
        }
        if nonblock {
            return EAGAIN;
        }
        if akuma_exec::process::should_interrupt_blocking_syscall() {
            return EINTR;
        }
        let tid = akuma_exec::threading::current_thread_id();
        if !super::pipe::pipe_check_set_reader(rx, tid) {
            akuma_exec::threading::park_indefinitely();
        }
    }
}

// ============================================================================
// Introspection
// ============================================================================

/// `(live sockets, bound names)` — the boot self-tests' leak check.
///
/// Exposed because every accumulating leak class in this design is invisible
/// from userspace and shows up only as a drift in these two numbers: a name left
/// behind by a closed listener (which makes every later `bind` fail
/// `EADDRINUSE`, so the service can never restart), and a server endpoint queued
/// but never accepted.
///
/// `kernel_tests`-gated because `test_unix_table_returns_to_baseline` is its
/// only caller — in a `no-tests` build an ungated accessor is dead code.
#[cfg(kernel_tests)]
#[must_use]
pub fn table_stats() -> (usize, usize) {
    with_table(|t| (t.len(), t.name_count()))
}
