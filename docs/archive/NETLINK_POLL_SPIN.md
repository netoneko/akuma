# An idle netlink socket polled readable: Chromium spun a core (2026-11-30)

## Symptom

Chromium was run under the kiosk compositor on yoga7 (`nosmp`; [KIOSK_RS_WGPU_FRAMEBUFFER.md](KIOSK_RS_WGPU_FRAMEBUFFER.md)).
It worked, but the CPU was saturated. The kiosk session's one-minute `ps` snapshots put almost all
of it in two threads of Chromium's browser process: ThreadPoolServiceThread at 34 CPU-s per
minute and ThreadPoolForegroundWorker at 23. The compositor used 1–2 s. The amd64 kernel's recv
tripwire (`crates/akuma-kernel-amd64/src/sock.rs`) fired every ~35 s:

```
[recv-spin] pid=86 task=20 fd=39 ret=-11 len=8192 flags=0x0 calls=50000 in 791040us family=inet
[recv-spin]   fd 39 is not a socket
```

That's about 63 000 `recvfrom` calls a second on one fd, each returning `EAGAIN`.

## Cause

fd 39 was a `NETLINK_ROUTE` socket: Chromium's network-change watcher (`AddressTrackerLinux`).
Akuma implements it as a stub (`crates/akuma-syscalls-glue/src/netlink.rs`). It queues an
acknowledgement for each request that asks for one, and `recv` returns `EAGAIN` when none is
queued. It's not in the socket table, which is why the tripwire says "not a socket".

`epoll_check_fd_readiness` had no arm for `FileDescriptor::NetlinkRoute`. The fd fell into
`FdState::Unmodelled`, which answers "ready" for whatever was asked. So Chromium's epoll returned
it as readable on every wait, `recv` said `EAGAIN`, and the loop repeated indefinitely.

The same trap bit twice before: a nested epoll ([EPOLL_ONESHOT_AND_NESTED_SPIN.md](EPOLL_ONESHOT_AND_NESTED_SPIN.md))
and the tap device. Both are recorded in `FdState::Unmodelled`'s own comment.

## Fix

`FdState::Netlink { pending }` in `akuma-syscalls-poll`: readable exactly while an acknowledgement
is queued (`NetlinkAcks::has_reply`), always writable. Glue's poll maps `NetlinkRoute` to it. The
host test `an_idle_netlink_socket_is_writable_but_not_readable` pins it, and the exhaustive
mask test lists the new state.

## Verification

- `cargo test -p akuma-syscalls-poll`: 50 passed.
- The amd64 (`headless`) and AArch64 kernels check clean.
- Open: a yoga7 rerun of the kiosk session, checking that the `[recv-spin]` lines are gone and
  that the browser's idle CPU drops.

## Still open

- `socket(AF_INET6, …)` is unsupported (46 refusals in the same boot). Chromium falls back to
  IPv4. This is a candidate for the flaky connectivity seen in the same session.
- Any other `FileDescriptor` kind that reaches `Unmodelled` has the same shape. A new pollable
  kind needs its own `FdState` variant.

## Background

- [EPOLL_ONESHOT_AND_NESTED_SPIN.md](EPOLL_ONESHOT_AND_NESTED_SPIN.md): the nested-epoll instance of the same trap
- [KIOSK_RS_WGPU_FRAMEBUFFER.md](KIOSK_RS_WGPU_FRAMEBUFFER.md): where it was found
