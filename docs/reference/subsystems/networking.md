# Networking

The native stack uses smoltcp **0.14.0**, with default features disabled and
`auto-icmp-echo-reply` explicitly enabled: incoming pings to assigned addresses
receive automatic replies with or without ICMP sockets. IPv4 raw ICMP and
datagram ping sockets are supported. See [the upgrade audit](../../archive/SMOLTCP_0_14_UPGRADE.md)
for retained upstream TCP/DHCP fixes and validation limits.

Current-state architecture for how packets and socket syscalls flow in Akuma.
For the rump stack internals see [`rump-stack.md`](rump-stack.md).

> **Stability: B (verify behaviour).** The box model, the two stacks, and
> `connect(2)` semantics are settled and pure-function tested.
> [The native data path](#the-native-data-path) was **C** until 2026-08-17,
> when four defects behind
> `archive/SOCKET_DELAYED_FIRST_BYTE_HANG.md` were root-caused and fixed
> (spurious `ETIMEDOUT` caps, unimplemented `SO_RCVTIMEO`, an EPOLLOUT edge
> that never re-armed, and a connecting socket reported as read-closed). It is
> B rather than A because it is still poll-driven with no NIC interrupt and
> posts one RX buffer at a time. Read
> [Divergences from Linux](#divergences-from-linux-native-stack) before
> concluding that a client bug is a client bug.

## ICMP sockets and network proc files

Both kernel families dispatch native IPv4 ICMP through the shared socket layer.
`SOCK_DGRAM/IPPROTO_ICMP` sends echo requests with a kernel-owned identifier
and checksum, receives matching echo replies without an IP header, and exposes
its identifier through bind/getsockname's `sin_port`. `SOCK_RAW/IPPROTO_ICMP`
sends caller-supplied ICMP bytes and receives all local ICMP types with a
synthesized IPv4 header retaining the received TTL. IP_HDRINCL, multicast IP
options and SO_TIMESTAMP return ENOPROTOOPT; IP_TTL is supported. Queues are
bounded to eight packets and 12 KiB per direction. Maximum send payload is
1,480 bytes. SO_RCVTIMEO and signal interruption use the existing yarn waits;
poll/epoll/select use the shared message readiness map.

Both mount the same proc filesystem. `/proc/net/route` reports the actual
default route and connected eth0 subnet in Linux's tab-separated hex format.
`/proc/net/arp` currently reports only the Linux header: smoltcp's neighbor cache
has no public iterator, so the file does not enumerate its contents.
`/proc/net/dhcp` is Akuma-specific, with a first-line comment and key=value
lease state: enabled, state, address/prefix, router, DNS, server and server
identifier, advertised lease seconds, obtained uptime in microseconds, and
starts/leases/deconfigurations/last-event counters. Unavailable lease duration
is `unknown`; absent optional values are `none`. Deconfiguration clears the
lease fields. Static fallback addresses are not reported as DHCP leases.

Details and verification limits: [ICMP/proc implementation audit](../../archive/AKUMA_PING_AND_PROC_NET.md).

Caught, unmasked SIGALRM handlers can interrupt an ICMP receive even with
SA_RESTART, so timeout handlers can run. If such a handler returns, the ICMP
receive reports EINTR and the caller must retry; it is not automatically
restarted. The extra alarm check respects signal masks and ignored dispositions. TCP/UDP restart policy is
unchanged. The implementation uses the existing yarn wait with a predicate
supplied by shared syscall glue.

## The box model

Akuma routes AF_INET (socket-family) syscalls **per box**, keyed on a process's
`box_id`.

- **Box 0** is the root box every process starts in.
- A process can spawn into or `join_box` into another box for isolation.
- Each box has its own network stack assignment: **native (smoltcp)** or
  **rump**.
- The kernel's dispatch hook (`intercept_box_syscall` in `src/rump_proxy.rs`)
  enforces this as a hard guarantee: a socket syscall from a rump box, or any
  syscall on a rump-owned fd, can never fall through to smoltcp.

Source: `src/rump_proxy.rs` (header + `intercept_box_syscall`).

## The two stacks

| | Native (smoltcp) | Rump (NetBSD) |
|---|---|---|
| **NIC** | NIC0 (always present) | NIC1 (`/dev/net/tap0`), needs `RUMP_NIC=1` |
| **L2 path** | In-kernel smoltcp | Userspace `/bin/rump_server` over a raw tap |
| **SSH** | Userspace `/bin/sshd` over smoltcp | Userspace `/bin/sshd` over rump |
| **Default for box 0** | Yes (normal builds) | Yes when `rump-default` feature is on (devbox) |
| **In-kernel HTTPS** | No (`kernel-tls` was deleted — use a userspace tool) | No (use a userspace tool) |

There used to be an additional row here for an in-kernel SSH server that ran
only over smoltcp; it was deleted 2026-08-10 along with the in-kernel shell
behind it — see `docs/archive/BUILTIN_SSH_REMOVAL.md`. SSH is the userspace
`/bin/sshd` (`docs/reference/subsystems/ssh.md`) on both stacks now.

### When is each used?

- **Default build** (`cargo run --release`): box 0 = smoltcp. Rump is opt-in
  per box via a herd `stack=rump` service (see `archive/RUMP_PLUS_HERD.md`).
- **Devbox** (`devbox` feature + `--no-default-features`): smoltcp is compiled
  out entirely. Box 0 = rump. There is no native stack at all.

## How box 0 gets its stack

### Native (default build)

Box 0 starts on smoltcp. NIC0 is initialised by the kernel at boot; DHCP runs
on the in-kernel stack. No userspace process owns the stack.

### Rump-default (devbox)

> **Deferred (2026-07-19):** the default devbox is now **devbox-smoltcp** (box 0
> on the native smoltcp stack + real shared-kernel SMP; see
> [`smp-shared.md`](smp-shared.md)). `rump-default` still works but is no longer
> the recommended devbox.

At boot, `rump_proxy::start_default_stack` (`src/rump_proxy.rs:1284`) runs when
the `rump-default` feature is on:

1. Checks `akuma_net::rump_tap::is_ready()` (NIC1 exists). If not, logs and
   returns — box 0 stays native (no-op in a devbox without `RUMP_NIC=1`).
2. `mark_box_rump(0)` — marks box 0 as a rump box **before** spawning the
   server, so subsequent box-0 socket syscalls route to the proxy (which waits
   for the handshake).
3. Spawns `/bin/rump_server --net --fd 3 --log /var/log/box/0/rump_server.log`
   in box 0. The server's own pid is excluded from interception.
4. `attach_server(0, pid)` — wires the kernel sysproxy channel onto the
   server's fd 3 and handshakes in a kthread (~5s: `rump_init` + DHCP over
   `/dev/net/tap0`).

After that, **every ordinary unboxed process** (login shell, sshd, curl, meow)
has its socket syscalls transparently routed to box 0's `rump_server` over that
channel. No herd box, no `box_root`, no `join_box`.

> `main` does **not** block on the handshake — rump_server's rumpsp fiber is
> cooperatively scheduled and only advances while the host scheduler keeps
> churning. `main` must return so herd starts + the background loop pumps the
> fibers. herd's `sshd` `start_delay_ms` + `restart` cover the ~5s bring-up.
> Source: `src/rump_proxy.rs:1312-1321`.

## Syscall routing detail

For a socket-family syscall (or any syscall on an fd the rump proxy owns),
`intercept_box_syscall` forwards it to the box's `rump_server` over the fd-3
kernel pipe pair. The proxy is **synchronous on the calling thread** — every
round-trip blocks the caller until the server replies.

AF_UNIX socketpairs (syscall 199) are **excluded** from proxying: they are pure
local IPC, never networking, so they always run natively regardless of the
box's stack. This matters for Rust's `std::process::Command`, which uses
`socketpair(AF_UNIX, ...)` as its exec-status channel for every subprocess
spawn. Source: `crates/akuma-rump/src/syscall_translation.rs`,
`archive/OPTIONAL_SMOLTCP.md`.

## TCP buffers on the native stack

A sender has at most one receive buffer in flight a round trip, so the buffer sets a download's ceiling. `akuma_net::tcp_mem` owns the sizes:

| | default | set with |
|---|---|---|
| receive | 4 MiB, max 16 MiB | `/proc/sys/net/ipv4/tcp_rmem` (`min default max`, or the default alone), `SO_RCVBUF` |
| send | 512 KiB, max 16 MiB | `/proc/sys/net/ipv4/tcp_wmem`, `SO_SNDBUF` |

- The files are writable by root on the host, not in a box. The socket options work until the socket connects (the window scale is agreed in the first packet); `getsockopt` tells the real size.
- Buffers above 16 KiB come from a budget (`tcp_mem::set_budget`; amd64: 1/8 of the heap, other kernels: none), one taking at most 1/8 of what is left. Without budget or heap a socket gets 16 KiB. The eight sockets of a listener's pool, which `accept` hands out, get the defaults up to 256 KiB, each at most 1/64 of what is left.
- TCP sockets leave the set only through `sockets::remove_tcp`, which returns the buffers to the budget.
- A closed socket with unread data resets its peer once its own data is acknowledged, and stays in the set until the reset has left. A send on a dead connection is `EPIPE`, never a wait ([record](../../archive/CLOSED_SOCKET_NO_RESET.md)).
- A send buffer above 16 KiB runs Reno; a smaller one has no congestion control.
- **A full transmit queue makes the stack wait, it does not drop.** `QueuedDevice::has_room` refuses a transmit token at three quarters full (not for a driver that has taken nothing for 50 ms), and the driver wakes the stack when `FrameQueues::take_refused` says so.
  The loopback ring does the same with 4 of its 32 slots left. A driver asks its card for room (`Card::tx_has_room`) before it takes a frame off the queue.

**The machine's own address goes round the loopback ring** (`LoopbackAwareDevice::set_own_address`, ARP included), so host and boxes reach each other by it.

Background and measurements: [`archive/TCP_RECEIVE_WINDOW_16K.md`](../../archive/TCP_RECEIVE_WINDOW_16K.md).

## `connect(2)` semantics on the native stack

**A connect is bounded.** `CONNECT_TIMEOUT_US` (10 s, `crates/akuma-net/src/smoltcp_net/consts.rs`)
caps how long a socket may sit in `SynSent`; `poll()` sweeps a small
`connecting` list and aborts anything past the deadline, flagging it so
`SO_ERROR` answers `ETIMEDOUT` rather than the `ECONNREFUSED` a bare `Closed`
socket would imply. Until 2026-08-20 only the *blocking* path had a cap
(`finish_connect_wait`), so a non-blocking connect to a black hole retransmitted
its SYN forever — smoltcp never gives up unless a `timeout` is set, and nothing
set one.

smoltcp's own `Socket::set_timeout` is deliberately **not** used for this: it is
an *inactivity* timeout armed in every state, so it would also abort an idle
`Established` connection — an ssh session at a prompt, a keep-alive pool, or a
stream whose next byte is slow, which is the exact class
[`../../archive/SOCKET_DELAYED_FIRST_BYTE_HANG.md`](../../archive/SOCKET_DELAYED_FIRST_BYTE_HANG.md)
spent four bugs eliminating. Verified 2026-08-20: a connect to `10.255.255.1`
ends at 10 002 ms with `SO_ERROR=110`, while an idle SSH session survives 25 s.


smoltcp's `tcp::Socket::connect` refuses any socket that is not `Closed`, so the
socket layer classifies the current TCP state *before* dialing
(`connect_step`, `crates/akuma-net/src/socket.rs`):

| Socket state | `connect` returns |
|---|---|
| `Closed`, `Listen`, or any teardown state | dials (a real SYN) |
| `Established` | `0` — success |
| `SynSent` / `SynReceived`, non-blocking caller | `EALREADY` |
| `SynSent` / `SynReceived`, blocking caller | waits for completion, **without re-issuing the SYN** |

`Established` answering *success* rather than POSIX's `EISCONN` is deliberate:
the redial is how the standard non-blocking idiom collects a completed connect
(`connect` → `EINPROGRESS` → poll → `connect`), and hiredis — so `redis-cli` —
uses exactly that. Reporting an error there made every local client fail against
a healthy listener.

Failure errnos are **distinct**, which they were not before 2026-08-16:

| Errno | Means |
|---|---|
| `ECONNREFUSED` | the socket reached `Closed` — RST, or the stack gave up |
| `ETIMEDOUT` | still half-open at the 10 s deadline |
| `EADDRNOTAVAIL` | smoltcp `Unaddressable` — unroutable remote, or a zero local port |
| `ENETDOWN` | no network stack at all |

`bind(addr, 0)` allocates an ephemeral port for TCP as well as UDP; storing the
literal 0 made the following `connect` unaddressable. Both rules are
pure-function-tested (`connect_state_tests`, `crates/akuma-net/src/tests.rs`).

Every local port the kernel picks comes from **one counter**,
`akuma_net::socket::alloc_ephemeral_port`: smoltcp's `tcp_connect`, `bind(0)`,
`connect`, a UDP send (and so DNS), and the wasm kernel's sockets. `init` seeds it
from the RNG (`seed_ephemeral_port`), so the first port after boot is not 49152.
Never add a second counter
(`archive/AKUMA_WASM_RUNTIME_SEAM_AND_PORTS.md`).

There is **no IPv6**: smoltcp is built `proto-ipv4` only, and `sys_socket`
returns `EAFNOSUPPORT` for any domain but `AF_INET` (2) — which is the `errno:
97` line servers print when they try to bind `::` first. See
`archive/DEVBOX_ISSUES.md` Issue 9.

The AArch64 platform kernels park published user tasks during socket waits, with
short timed wakeups to pump the network. Boot and idle contexts use bounded halt
laps. See [the incident record](../../archive/AARCH64_TOKIO_SOCKET_PARK.md).

## The native data path

Everything below is the **smoltcp** stack only. The rump stack's data path is
the sysproxy round-trip described in [`rump-stack.md`](rump-stack.md).

### The whole flow

```mermaid
flowchart TD
    subgraph app["userspace"]
        BR["blocking read/recvfrom/recvmsg"]
        NBR["non-blocking read → EAGAIN"]
        EP["epoll_pwait / ppoll / pselect6"]
    end

    subgraph sc["src/syscall"]
        NETRS["net.rs / fs.rs<br/>fd → socket idx, O_NONBLOCK, bounce buffer"]
        POLLRS["poll.rs<br/>epoll_check_fd_readiness()"]
    end

    subgraph netc["crates/akuma-net"]
        SOCK["socket.rs<br/>SOCKET_TABLE + KernelSocket"]
        WAIT["wait_until()<br/>poll ×64 → blocking_relax()"]
        POLLFN["smoltcp_net::poll()<br/>NETWORK lock → iface.poll()"]
    end

    subgraph dev["device"]
        VDEV["LoopbackAwareDevice"]
        LOOP["loopback: LoopbackRing<br/>(127.x frames, intercepted in TxToken;<br/>fixed 32-slot ring, no per-packet alloc)"]
        VIO["VirtioSmoltcpDevice<br/>ONE 2 KB rx_buffer, one rx_token"]
    end

    MAIN["async main loop<br/>src/main.rs netpoll drain<br/>while poll() capped at 64"]

    BR --> NETRS --> SOCK --> WAIT --> POLLFN
    NBR --> NETRS
    EP --> POLLRS --> SOCK
    EP -->|"once per iteration"| POLLFN
    MAIN --> POLLFN
    POLLFN --> VDEV
    VDEV --> LOOP
    VDEV --> VIO
    VIO <-->|"receive_begin / poll_receive /<br/>receive_complete — NO IRQ"| QEMU["virtio-net (QEMU SLIRP)"]
    POLLFN -->|"PollResult::SocketStateChanged"| WAKE["wake_all() on every KernelSocket<br/>(latency only — see below)"]
    WAKE -.-> EP
    WAKE -.-> WAIT
```

### Nothing here sleeps on a wakeup it can miss

**There is no virtio-net RX interrupt.** `VirtioSmoltcpDevice::receive` is a
two-phase `receive_begin` → `poll_receive` → `receive_complete` sequence with no
IRQ handler behind it; the stack advances only when something calls
`smoltcp_net::poll()`. Four things do:

| Driver | Site | Cadence |
|---|---|---|
| async-main netpoll drain | `src/main.rs` (`while poll()`, capped at 64) | every main-loop iteration |
| `epoll_pwait` / `ppoll` / `pselect6` | `src/syscall/poll.rs` | once per loop iteration; the sleep between iterations is capped at `BLOCKING_POLL_INTERVAL_US` = **10 ms** (1 ms if any polled fd is a rump fd) |
| blocking socket ops | `wait_until` in `crates/akuma-net/src/socket.rs` | up to 64 polls per round, then `blocking_relax()` |
| post-op flush | tail of `socket_send` / `socket_recv` | once per syscall |

The consequence is worth stating plainly, because it rules out a whole class of
hypothesis: **`KernelSocket::wakers` is a latency optimisation, not a
correctness mechanism.** Both waiting shapes re-check their predicate on a
bounded cadence whether or not a wake ever arrives — `sys_epoll_pwait` re-polls
at least every 10 ms, and `wait_until` re-polls after every `blocking_relax()`.
So a socket reader that never wakes cannot be explained by a dropped
`Waker`. Either the readiness predicate stays false, or the bytes never reached
the smoltcp socket. (This is the audit finding that retires the "lost wakeup"
working hypothesis in `archive/SOCKET_DELAYED_FIRST_BYTE_HANG.md`; see
[`../../runbooks/debug-delayed-first-byte.md`](../../runbooks/debug-delayed-first-byte.md).)

### RX is one 2 KB buffer at a time

`VirtioSmoltcpDevice` posts a **single** receive buffer at a time. One is
posted, the device fills it, `receive()` hands it to smoltcp and posts the next.
smoltcp's `iface.poll()` loops on `receive()`, but the freshly posted buffer is
usually not filled yet by the time `poll_receive()` is asked, so **a poll pass
commonly nets one frame**.

> **Corrected 2026-08-30.** This said "a single `rx_buffer: [u8; 2048]` and a
> single `rx_token`", which was wrong on both counts by then. The buffer is
> `RX_BUFFER_LEN` — **65,568** bytes on every build — because Firecracker will not read a frame from the tap until the
> driver has posted 65,562 bytes of receive capacity in total
> (`archive/AKUMA_FIRECRACKER_KVM.md` §5.1). And it is not a struct field: it
> lives in BSS, because `NetworkState` is built on the kernel stack before being
> moved into the `NETWORK` static. It is now a one-slot
> `akuma_net::frames::FrameArena`, and the device holds a `FrameLease` on it for
> exactly the window the NIC owns it by DMA
> (`archive/AKUMA_NET_SPLIT.md` §4.2/§4.3). The one-frame-per-pass property this
> section is about is unchanged.

That is a throughput property, not a correctness one — QEMU defers rather than
drops when the guest has no free RX buffer — but it sets the ceiling: a client
parked in `epoll_pwait` drains a burst at roughly one MTU per 10 ms poll pass
until a read makes the loop hot. It is the structural reason a response that
trickles in sub-second chunks behaves nothing like the same body delivered as
one delayed burst.

### Readiness reporting

`epoll_check_fd_readiness` (`src/syscall/poll.rs`) is the single readiness
oracle for `epoll_pwait`, `ppoll` **and** `pselect6`. For a TCP `Socket` fd:

| Reported | Condition | Source |
|---|---|---|
| `EPOLLHUP` | `!is_active()` — socket fully dead; **suppresses IN/OUT** | `socket_is_dead_tcp` |
| `EPOLLIN` | `can_recv()` **or** (`!may_recv()` and the connection reached `Established`) — the second arm is how a FIN surfaces as a readable EOF | `socket_can_recv_tcp` → `tcp_recv_ready` |
| `EPOLLOUT` | `can_send()` | `socket_can_send_tcp` |
| `EPOLLRDHUP` | `!may_recv()` **and** the connection reached `Established` | `socket_peer_closed_tcp` |

Two guards in that table are load-bearing, and each of them is a fixed bug:

- `!is_active()` is deliberately **not** an `EPOLLIN` source. A `Closed` socket
  would otherwise report readable forever and spin the caller through
  `recv → EAGAIN → epoll → EPOLLIN`.
- **"reached `Established`"** (`tcp_reached_established`,
  `crates/akuma-net/src/socket.rs`) is what separates "the peer closed the read
  side" from "the handshake has not finished yet". smoltcp answers both with
  `may_recv() == false`, and in `SynSent` it *also* answers
  `is_active() == true` — so the earlier `is_active() && !may_recv()` test
  advertised a socket that was still shaking hands as readable-at-EOF **and**
  `EPOLLRDHUP`, while a non-blocking `recv` on it returned `Ok(0)`. A client
  that polled inside that one-round-trip window concluded the connection was
  dead and parked forever *without ever sending its request*. Pure-function
  tested (`recv_eof_state_tests`, `crates/akuma-net/src/tests.rs`).

Edge-triggered registrations keep a per-fd `last_ready` mask and report
`revents & !last_ready`. That mask is refreshed only *inside* `sys_epoll_pwait`'s
loop, so a level transition that happens and un-happens between two passes is
invisible and the edge never fires again. The I/O syscalls are the only code that
witnesses those transitions, so **both** directions have to report them:

| Reset hook | Called from | Clears |
|---|---|---|
| `epoll_on_fd_drained(fd)` | `recvfrom` / `recvmsg` / `read` — after every successful read *and* every `EAGAIN` | `EPOLLIN` |
| `epoll_on_fd_write_blocked(fd)` | `sendto` / `sendmsg` / `write` — after every **short** write *and* every `EAGAIN` | `EPOLLOUT` |

The read hook resets on success as well as on `EAGAIN` because BoringSSL and bun
read one TLS record at a time and never drain to `EAGAIN`. The write hook did not
exist until 2026-08-17, and its absence was a hang: a client that filled the
16 KB transmit buffer and then waited for `EPOLLOUT` could wait forever, because
`epoll_pwait` drives `smoltcp_net::poll()` at the top of its own loop and so
often flushed the buffer before it ever observed `can_send()` go false.
Regression: `epoll_edge_rearm_symmetry` in the boot suite.

### Socket lifetime: never bypass the fd refcount

A `KernelSocket` is destroyed by the **last** close, not the first:
`KernelSocket::refs` counts fd-table references, `socket_clone_ref` bumps it
(fork's fd-table copy, `dup`/`dup2`/`F_DUPFD`) and `remove_socket` drops it.
That field exists because the first close used to destroy the socket under every
other fd still using it — the freed table slot **and** the smoltcp handle were
then reused by the next connection, splicing two unrelated TCP streams together
(TLS record bytes inside an SSH session → "message authentication code
incorrect").

The rule that follows: **anything holding a `FileDescriptor::Socket` releases it
through `sys_close`**, which removes the fd-table entry and drops exactly one
reference. Calling `remove_socket(idx)` directly while leaving the fd in the
table drops the socket now and drops it *again* when the owning process is
reaped — and process teardown is deferred, so by then the freed slot may belong
to somebody else.

That is not hypothetical. A boot self-test added on 2026-08-17 did exactly this,
and the second close landed on **sshd's listener** moments after the suite handed
the slot over. The symptom was maximally misleading: sshd bound, listened, and
sat in a healthy non-blocking accept loop forever, while every client got

```
kex_exchange_identification: read: Connection reset by peer
```

— which is the same line an exhausted listener backlog produces (see
`socket::MAX_BACKLOG`). `httpd` on :8080 kept serving normally, so the network
stack looked fine. The tell (an AArch64 reading; amd64's `[PSTATS]` names were wrong until 2026-12-08,
[`MEMFD_FTRUNCATE_SPARSE.md`](../../archive/MEMFD_FTRUNCATE_SPARSE.md) fix 3) was sshd's `[PSTATS]` line: `accept=N` climbing with
**no** `clone`, `write` or `close` alongside it, meaning not one connection had
ever been accepted since boot. Compare that against a known-good boot before
suspecting the network.

### The listener is a pool, and it has to be swept

`SocketType::Listener` is not one smoltcp socket but `MAX_BACKLOG` of them,
each already in `Listen` on the same port; a SYN lands on whichever one smoltcp
matches first, and `accept()` hands that handle out and creates a replacement.
The invariant that matters is that **a handle must always find its way back to
`Listen`**, and until 2026-08-20 one path did not: a connection that completed
its handshake and was then reset *before* anyone accepted it went to `Closed`
and stayed there. Nothing ever called `listen()` on a pool handle again.

Connect-then-RST churn — `SO_LINGER 0`, which is what a load generator, an
impatient client and a port scanner all do — therefore ground the pool down one
handle at a time. At zero listening handles the port answers every SYN with a
RST, for every process on it, permanently, until the listening fd is closed and
rebuilt. It looks exactly like the server having broken, which is how it was
first misdiagnosed: restarting nginx "fixed" it, because a restart rebuilds the
pool.

`listener_refresh` (`crates/akuma-net/src/socket.rs`) is the sweep. It runs on
both paths a server can reach the listener through — `accept()` and the poller
(`socket_can_recv_tcp`), the latter mattering because an event-driven server
never calls `accept` until a poll tells it to — and recycles any handle that is
not `Listen`/`SynReceived`/`Established`/`CloseWait` by `abort()` + `listen()`
**on the same handle**, so a listener under churn allocates nothing and cannot
be starved by a full socket table. `CloseWait` is deliberately *not* recycled
and *is* acceptable: a client that sent its whole request and closed leaves the
request sitting in that handle's receive buffer.

To see the pool, read the `BACKLOG` column of `/proc/net/tcp` —
`listening/pending/dead` per listener:

```
LOCAL_PORT,REMOTE_ADDR,STATE,BOX,BACKLOG
8080,0.0.0.0:0,LISTEN,0,32/0/0
```

A healthy listener sits at `N/0/0`. `dead` climbing is a listener eroding
toward permanent deafness; `0/0/N` is one that has already stopped answering.
The regression probe is
[`scripts/probes/listener_backlog_churn.py`](../../../scripts/probes/listener_backlog_churn.py),
which escalates churn counts until the listener stops answering and takes a
Linux target as its reference arm. Background:
[`../../archive/NGINX_MISSING_SYSCALLS.md`](../../archive/NGINX_MISSING_SYSCALLS.md) Issue E.

### Divergences from Linux (native stack)

These are the ones that change observable client behaviour. Several look like
client bugs from userspace.

| Behaviour | Akuma (smoltcp) | Linux |
|---|---|---|
| blocking `read`/`recv` on TCP | blocks indefinitely, or until `SO_RCVTIMEO` | same |
| blocking `write`/`send` on TCP | blocks indefinitely, or until `SO_SNDTIMEO` | same |
| `SO_RCVTIMEO` / `SO_SNDTIMEO` | honoured; `struct timeval`, zero means "block forever", readable back via `getsockopt` | same |
| blocking `connect` | `ETIMEDOUT` after 10 s | ~2 min (`tcp_syn_retries`) |
| non-blocking `connect` | `ETIMEDOUT` after 10 s (`CONNECT_TIMEOUT_US`), reported via `SO_ERROR` + `EPOLLHUP` | ~2 min (`tcp_syn_retries`) |
| `select(2)` `exceptfds` | always answered "none" — Akuma has no out-of-band data — but the set **is** written on every return path | set per real OOB/exceptional state |
| blocking UDP `recvfrom` | `ETIMEDOUT` after 10 s | blocks indefinitely |
| blocking `accept` | no timeout | no timeout |
| `SO_RCVBUF` / `SO_SNDBUF` | accepted and ignored; buffers are fixed at 16 KB each direction (`TCP_{RX,TX}_BUFFER_SIZE`) | honoured |
| `shutdown(2)` | implemented 2026-08-20. `SHUT_WR` sends the FIN (smoltcp `close()` → `FinWait1`, so the socket can still receive); `SHUT_RD` is local-only (`KernelSocket::recv_shutdown`, later `recv`s report EOF). Neither frees the fd | half-closes the connection |
| `TCP_NODELAY` | tracked, but Nagle is off unconditionally (`set_nagle_enabled(false)`) and delayed ACK is disabled | configurable |
| listen backlog | a **hard** ceiling of pre-created sockets (8), not a hint — past it the peer gets RST. Self-healing since 2026-08-20; census in `/proc/net/tcp`'s `BACKLOG` column | soft SYN-queue hint |
| `recv` on a connection the peer **reset** | `ECONNRESET`. Distinct from a graceful FIN, which stays `read() == 0` | same |
| address families | `AF_INET` only; `AF_INET6` is `EAFNOSUPPORT` | both |
| `recv*(…, MSG_ERRQUEUE)` | always `EAGAIN`: no error queue is kept, `IP_RECVERR` reports nothing. Never return data to it: libslirp asks before every `recvfrom` and drops what it gets ([`MSG_ERRQUEUE_ATE_DATAGRAMS.md`](../../archive/MSG_ERRQUEUE_ATE_DATAGRAMS.md)) | the queued ICMP errors, else `EAGAIN` |
| zero-length `send`/`recv` | sends/reads nothing and returns 0. A TCP `recv(…, 0)` first waits for data. `alloc_net_bounce` never returns a buffer longer than asked for | returns 0 at once |
| socket budget | 128 fds (`socket::MAX_SOCKETS`) over 32–256 smoltcp sockets depending on features, 32 KB of heap each | ulimit-bound |

The first three rows were the opposite of this until 2026-08-17, and they are
worth knowing about because the old behaviour is what a stale binary or an older
branch still does: a blocking TCP read was capped at **30 s** and a blocking
write at **5 s**, both surfacing as `ETIMEDOUT` at a deadline that existed
nowhere in the client, and `SO_RCVTIMEO`/`SO_SNDTIMEO` were accepted by
`setsockopt` and silently dropped — with no `getsockopt` arm, so a client could
not even detect the loss. `socket_recv`/`socket_send` now take the per-socket
timeout (`KernelSocket::{rcvtimeo_us,sndtimeo_us}`, `None` = forever).
Regression: `socket_timeout_option_roundtrip` in the boot suite.

`userspace/probes/nettest/rust/` has probes that measure every row above from inside
the guest — `nettest-std rcvtimeo` and `nettest-std sweep` in particular. The
procedure is [`../../runbooks/debug-delayed-first-byte.md`](../../runbooks/debug-delayed-first-byte.md).

### Interface introspection (`ifconfig`, `SIOCGIF*`, `/proc/net/dev`)

**2026-09-05: the byte layout moved to `crates/akuma-syscalls-net`** — a
dependency-light leaf (only `akuma-syscalls-linux`) holding the `struct ifreq`
marshalling, the `SIOCGIFCONF` record + 40-byte stride, the netmask/broadcast
derivation, and the `/proc/net/dev` column format, all host-tested. Both kernels
now consume it: `akuma-syscalls-glue::net` (aarch64) and `crates/akuma-kernel-amd64/src/fd.rs` (the
amd64 port, which had none of this before and where `busybox ifconfig` now
works). The extraction is specifically so the stride trap below can only be
written once. The glue keeps the user-memory reads/writes and the
`FileDescriptor::Socket` gate; the crate decides the bytes.

Added 2026-08-24 so `ifconfig`/`ifconfig -a`/`ifconfig <name>` work — **read-only**;
no `SIOCSIF*` (`ifconfig up/down`, address changes) or `AF_NETLINK`/`RTM_GETLINK`
(`ip addr`, glibc's netlink-based `if_nameindex()`) are implemented, so tools
that enumerate interfaces via netlink instead of `/proc/net/dev` still won't see
anything.

Two synthetic interfaces are reported, matching the one real smoltcp interface
(`LoopbackAwareDevice` handles both addresses at the device layer, not two
NICs): `lo` (127.0.0.1/8, fixed) and `eth0` (live IP/netmask/MAC/MTU via
`akuma_net::smoltcp_net::interface_snapshot()`). `/proc/net/dev`
(`crates/akuma-vfs-glue/src/proc.rs`, shared with the amd64 kernel) reports real
bytes, packets and drops per interface since 2026-10-07. Until then every field
was a literal `0`, so `ifconfig` could not tell a NIC moving nothing from one
moving thousands of frames a second. The counters are
`akuma_net::ifstats` (`crates/akuma-net-nic/src/ifstats.rs`): relaxed atomics,
no allocation, counted in `LoopbackAwareDevice` — the one place every frame
passes — so virtio, the Realtek and the wifi `Queued` link all get them with no
per-driver code. `eth0` counts frames the stack received off the wire (after the
127/8 martian filter, whose drops are `rx drop`) and frames handed to the
device (`tx drop` is the driver's own refusal, where it reports one); `lo` counts
the loopback ring, RX and TX equal. The errs/fifo/frame/colls/carrier columns
are untracked and stay `0`. Verified on the ryzen metal: `ifconfig eth0` went
from RX 55 / TX 33 packets to RX 99 / TX 72 across one DNS lookup.

`src/syscall/term.rs` dispatches `SIOCGIFCONF` / `SIOCGIFFLAGS` / `SIOCGIFADDR`
/ `SIOCGIFNETMASK` / `SIOCGIFBRDADDR` / `SIOCGIFMTU` / `SIOCGIFHWADDR` to
`src/syscall/net.rs`'s handlers before the `fd > 2 → ENOTTY` gate that every
other ioctl on a non-tty fd hits (same discipline as the pre-existing
`FIONBIO`/`FIONREAD` socket arms) — fd must resolve to `FileDescriptor::Socket`.

**The one non-obvious byte-layout trap:** `SIOCGIFCONF`'s output buffer is a
sequence of `struct ifreq` records, and callers stride it by
**`sizeof(struct ifreq)` = 40 bytes** (16-byte name + the union sized to its
*largest* member, `struct ifmap`, not by how much of the union a given ioctl
actually fills). A first implementation used a tightly-packed 32-byte record
(name + the 16-byte `sockaddr` `SIOCGIFADDR` needs) — busybox `ifconfig -a`'s
own name+address parsing read record 0 fine but landed record 1 mid-`sockaddr`,
producing a garbage name and `ifconfig: : error fetching interface
information: Device not found`. Padding the record to the full 40 bytes fixed
it. `sys_ioctl_siocgifconf` in `src/syscall/net.rs` has the record layout.

**Test coverage: `nettest-connect ifconfig`** (`userspace/probes/nettest/rust/connect`),
added the same day specifically because the stride bug above was caught by a
one-off manual `ifconfig` run, not by anything repeatable — every other check
on this path up to that point was "run `ifconfig`, read the output." It calls
every `SIOCGIF*` ioctl directly on both interfaces, and cross-references each
`SIOCGIFCONF` record's address against that interface's own direct
`SIOCGIFADDR` — the exact comparison a stride bug breaks — rather than trusting
`ifconfig`'s own parsing to surface a mismatch. Hand-rolled `ioctl`/`ifreq`
layout (same reasoning as this file's `poll` bits: `libc` doesn't consistently
expose these for the musl target). Verified 2026-08-24: **29/29** against
Akuma and, since it is a static `aarch64-unknown-linux-musl` binary, **29/29**
against real Linux too (`docker run --platform linux/arm64 alpine`) — the A/B
this file's philosophy asks for. Not yet wired into the boot suite or
`docs/runbooks/verify-trim-fat-change.md`'s Tier 3 table.

## Stacks, loopback, namespaces and the threads that drive them

One picture of how a socket call reaches a wire (or a loopback ring), which namespace decides what, and **which
thread moves the packets**. Nothing in the stack takes the NIC's interrupt, so "who pumps" is the first question
for any hang.

```text
 USERSPACE                (a "namespace" here is a box: box_id + its mount namespace; there is no net namespace)
 ┌───────────────────────┐  ┌───────────────────────────────┐  ┌──────────────────────────────────┐
 │ box 0 (host root)     │  │ box N, private mount ns       │  │ box M, stack=rump                │
 │ AF_INET sockets       │  │ AF_INET sockets               │  │ AF_INET sockets                  │
 │ may use 127.0.0.0/8   │  │ private_loopback=true: may NOT│  └───────────────┬──────────────────┘
 └──────────┬────────────┘  │ initiate 127.0.0.0/8 or 0.0.0.0│                 │ intercept_box_syscall
            │               │ (inherited fds keep the parent's│                 ▼ (src/rump_proxy.rs)
            │               │  policy)                      │       sysproxy ─► /bin/rump_server ◄─ NIC1 tap
            │               └──────────────┬────────────────┘       (NetBSD stack, its own loopback)
            └──────────────┬───────────────┘
                           │ AF_UNIX ──► akuma-net-unix (pipes, no NIC, no smoltcp; abstract names are per box)
                           ▼ AF_INET
 ┌─ akuma-net ───────────────────────────────────────────────────────────────────────────────────────┐
 │ SOCKET_TABLE  one per KERNEL, shared by every native box: KernelSocket{ box_id, private_loopback,  │
 │               bind_ip, wakers, … }      lock order: SOCKET_TABLE ─► NETWORK                        │
 │ wait_until(cond): { poll() ×≤64 ; cond? ; blocking_relax() }   ← every blocking accept/connect/recv│
 │                                                                                                    │
 │ NETWORK (spinlock) ─ ONE smoltcp Interface per kernel: addrs = DHCP/static + 127.0.0.1/8           │
 │      iface.poll() loops ingress ⇄ egress until idle; a loopback SYN, SYN-ACK and ACK all complete  │
 │      inside ONE poll()                                                                             │
 └───────────────────────────────────────────┬────────────────────────────────────────────────────────┘
                                             ▼
 ┌─ akuma-net-nic ───────────────────────────────────────────────────────────────────────────────────┐
 │ LoopbackAwareDevice                                                                                │
 │   TX token: frame src/dst is 127.x ─► LoopbackRing (32 slots × 2 KB, no alloc) ─┐  (diverted)      │
 │             otherwise ─────────────────────────────────────────────────────────┼─► ExternalDevice │
 │   RX: pops the ring first, then the wire; a 127.x frame FROM the wire is a martian and is dropped  │
 │ ExternalDevice = Virtio (NO RX IRQ, one posted buffer) | Rtl8169 | Queued (wifi) | Absent          │
 └────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

**Loopback never leaves the kernel and never reaches a namespace boundary:** all boxes share the one interface, the one
ring and the one socket table. The "private loopback" rule is a **policy on the socket** (`private_loopback`, checked
at `connect`/`sendto`), not a second loopback network. A private namespace therefore has no loopback of its own.

### Who calls `smoltcp_net::poll()` (the pump)

| kernel | pumps | the thread that blocks in `accept`/`connect`/`recv` |
|---|---|---|
| main, AArch64 | async-main netpoll drain (`while poll()` ≤64, then `schedule_blocking(NETPOLL_PARK_US)`; a loopback push rings `wake_netpoll`), `wait_until` laps, `epoll`/`ppoll`/`pselect6`, post-op flush | parks: `park_until = schedule_blocking`; other threads run |
| main, amd64 | `netpoll_daemon` thread (`crates/akuma-kernel-amd64/src/net.rs`), `wait_until` laps, epoll | `net_blocking_relax`: drops the BKL and halts, **but yields to the scheduler when a sleeper's deadline is due** |
| Taoxichuan / Shanghai / Denver, amd64 | the 100 Hz tick handler (one lap per tick), each core's idle thread (one lap per idle iteration), every `wait_until` lap; **no daemon thread**; a loopback push rings nothing (`wake_netpoll` is a no-op), the frame waits for the next lap | since 2026-11-19 the lap **parks** (`schedule_blocking`, 1 ms) when `NetMachine::can_park()`; before, it pumped and halted holding the core |
| Taoxichuan / Shanghai / Denver, AArch64 | the tick (core 0), the idle thread, `wait_until` laps | **still pumps and halts** (`can_park` defaults to `false`; not changed because it cannot be booted off a Mac) |

`netpoll` is one lap at a time (`IN_LAP`): the tick and a task-context pump never run it together, and the one that finds it
taken just returns.

### What this predicts

* A **loopback connect completes in one `poll()`**, so a single thread that connects and then accepts always works
  (the tokio kernels passed that all along). The thing that can fail is the *other thread*: a blocked waiter occupies a core,
  and on a kernel that does not preempt ring 0 only the waiter's own yields let a sibling (the connecting thread, or a
  `nanosleep` whose deadline passed) run. "The pump is starved" and "the scheduler is starved" look identical from outside;
  the pump here was fine.
* `KernelSocket::wakers` are a latency optimisation. Every wait re-checks its predicate each lap, so a hang is never a
  dropped waker: it is a waiter that never runs again, or a predicate that never becomes true.
* Namespaces change **policy**, not plumbing: nothing about a box changes which thread pumps, which ring a frame uses or
  which lock it takes.

Incident: [`../../archive/TOKIO_KERNELS_LOOPBACK_STARVATION.md`](../../archive/TOKIO_KERNELS_LOOPBACK_STARVATION.md).

## Port forwarding (host → guest)

`scripts/cargo_runner.sh` sets up SLIRP `hostfwd` rules:

- NIC0 (`net0`): `SSH_PORT→:22`, `HTTP_PORT→:8080`, `MODEL_PORT→:11434`, etc.
  (`cargo_runner.sh:259`). `SSH_PORT` derives from `INSTANCE`.
- NIC1 (`net1`, rump): `RUMP_SSH_PORT` (default 2223) → `:22` on the rump
  SLIRP (`cargo_runner.sh:166`). This is how you reach the devbox's userspace
  sshd.

## Crate layout (2026-08-30)

| crate | what | `unsafe` |
|---|---|---|
| `akuma-dns` | the DNS A-record client as pure logic: wire format plus the resolver-walk/retransmit loop over caller-supplied effects (the `akuma-sntp` shape) | none — `forbid` |
| `akuma-net` | smoltcp stack (`smoltcp_net/`, 13 modules), the AF_INET socket table, DNS (`dns::resolve_ipv4`, which wires `akuma-dns` to this crate's UDP sockets) | none — `forbid(unsafe_code)` |
| `akuma-net-nic` | DMA frame arenas, the virtio-net wrapper, smoltcp's `Device` impls, the MMIO doorbell, `nicstat`, the rump tap | **all of it** |
| `akuma-net-unix` | the AF_UNIX state machine | none — `forbid` |
| `akuma-net-yarn` | the readiness wait loop | none — `forbid` |

Every `unsafe` line in networking is in `akuma-net-nic`, behind one stated DMA
contract (`crates/akuma-net-nic/src/nic.rs`). Rationale and the moves that got
there: [`../../archive/AKUMA_NET_SPLIT.md`](../../archive/AKUMA_NET_SPLIT.md) §5.

## DNS: one resolver for every target (2026-10-18)

`akuma_net::dns::resolve_ipv4(host, timeout_us)` is the only resolver — the
syscall (`RESOLVE_HOST`, 300 on amd64), the SNTP bootstrap and the AArch64 boot
clock all come through it. It sends A queries over a plain UDP socket
(`akuma-dns`), walks the resolver list on a timeout **or an answer without a
record**, and retransmits every 1.5 s. Until 2026-10-18 AArch64 used smoltcp's
DNS socket (`smoltcp_net::dns_query`, now deleted along with that socket's slot)
and amd64 had its own copy (`crates/akuma-kernel-amd64/src/dns.rs`, deleted); they differed exactly
where it mattered: smoltcp fails on the first `NXDOMAIN`, and a resolver that
`NXDOMAIN`s a name another answers is a measured case (the HP box's uplink;
QEMU slirp's forwarder answered `NXDOMAIN` for `example.com` while `1.1.1.1`
answered, 2026-10-18).

**The resolver list is policy.** The configured resolver
(`smoltcp_net::static_ipv4().dns`) is always first; `dns::set_fallback_resolvers`
adds the rest. **amd64 sets Cloudflare then Google; AArch64 sets none**, so on
AArch64 a name never leaves the configured resolver — which also means an
`NXDOMAIN` from slirp's forwarder is final there, exactly as it was under
smoltcp. If that is wrong for AArch64, it is one call at boot, not a code change.

## Background

- `archive/SMOLTCP_MIGRATION_SUMMARY.md` — the smoltcp migration post-mortem.
- `archive/OPTIONAL_SMOLTCP.md` — making smoltcp optional for the devbox.
- `archive/NATIVE_STACK_INTERNET.md` — validating the native stack.
- `archive/RUMP_SYSPROXY.md` — the committed sysproxy design.
- `archive/HIJACK_VS_KERNEL_PROXY.md` — why kernel-side routing.
- `archive/REDIS_END_TO_END.md` — the two `connect`/`bind` bugs above, and why
  one errno for every failure hid both of them.
- `archive/AKUMA_NET_SPLIT.md` — the crate survey, its test coverage, and the
  `unsafe` audit that produced `frames.rs` (bounds/borrow-checked frame storage)
  and `nic.rs` (the one place the NIC's `unsafe` begin/complete API is called; the
  device is `akuma_virtio::net::NetRaw` since 2026-11-01,
  `archive/AKUMA_VIRTIO_IN_TREE.md`).
- `../../runbooks/run-redis.md` — a worked end-to-end server on this stack,
  including which guest ports the runner actually forwards.
