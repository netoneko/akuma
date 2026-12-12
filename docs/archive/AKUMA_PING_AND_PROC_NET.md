# IPv4 ping sockets and proc network diagnostics

2026-12-12. The yoga7 could acquire DHCP and answer incoming pings, but BusyBox
`ping -c1 -W2 1.1.1.1` failed with `can't create raw socket: Invalid argument`.
The native stack had neither ICMP sockets nor the route, ARP and DHCP files
that `wifi debug` collects.

## Implementation and ownership

All seven smoltcp 0.14.0 pins enable `socket-icmp` and `socket-raw`, retaining
`auto-icmp-echo-reply`. `akuma-net` extends its existing socket table with ICMP;
there is no second descriptor table. The existing `akuma-fdtable` path owns fds,
`akuma-syscalls-linux` supplies the syscall wire types, Pod/user-access copies
remain in glue, `akuma-syscalls-poll` maps message readiness through `FdState::Udp`,
and `akuma-net-yarn` supplies blocking waits. `ENOPROTOOPT` is added to the
existing `akuma-primitives` errno vocabulary and its ABI test.

Both kernel families already use `akuma-syscalls-glue::net`: AArch64's syscall
dispatch calls `dispatch_socket`, while amd64's syscall vocabulary folds to
that same dispatcher (`usermode/dispatch.rs`; `sock.rs` documents this seam).
Both also already mount `akuma-vfs-glue::proc::ProcFilesystem`; amd64's `fd.rs`
no longer renders an independent proc view. The shared proc tree advertises
the new files through `akuma-procfs`, including stat/readdir/open/read.
`akuma-syscalls-net::proc_net` owns their allocation-free byte formats.

## Socket contract

- IPv4 `SOCK_DGRAM, IPPROTO_ICMP` accepts only echo requests (type 8/code 0,
  at least eight bytes). The kernel assigns an exclusive identifier in its own
  namespace on bind or first send, overwrites the caller's identifier, and
  recomputes the checksum with smoltcp's public Internet-checksum helper.
  `bind` and `getsockname` expose the identifier in network-order `sin_port`.
  `recvfrom` returns only echo replies matching that identifier, with source
  address and no IPv4 header. Request packets encountered in the ICMP queue
  are discarded. Explicit binds must name an assigned address or INADDR_ANY.
- IPv4 `SOCK_RAW, IPPROTO_ICMP` is allowed without a privilege check: Akuma's
  processes run as root. The caller supplies ICMP bytes; the raw transport
  preserves them, including their checksum. The kernel adds a minimal IPv4
  header with selected source address and TTL. Raw receive returns an IPv4
  header followed by the original ICMP bytes, for all identifiers and ICMP
  types, including errors. A connected socket filters its peer; a bound raw
  socket filters its local address. Raw `sin_port` is zero.
- `connect`, default-peer sends, read/write, sendto/recvfrom and the existing
  sendmsg/recvmsg message marshalling reach the same implementation. SO_TYPE
  reports raw=3 and datagram=2. SOCK_NONBLOCK/CLOEXEC retain existing fd behavior.
- `IP_TTL` accepts 1..255 or -1 (default 64). `IP_HDRINCL` returns
  `ENOPROTOOPT`, including attempts to set zero. Multicast IP options return
  `ENOPROTOOPT`: the stack has multicast disabled. `SO_TIMESTAMP` also returns
  `ENOPROTOOPT`; ancillary receive timestamps are unsupported. Existing
  SO_RCVBUF/SO_SNDBUF/SO_BROADCAST acceptance remains advisory; buffers are fixed.
- SO_RCVTIMEO uses the existing socket timeout and yarn wait: expiration is
  EAGAIN, interruption is EINTR, and an unset timeout waits indefinitely.
  Poll/epoll/select use the shared message readiness map and existing wake pass.
  amd64 already dispatches alarm(37) to `sys_alarm`; AArch64 musl uses setitimer.
  A caught, unmasked SIGALRM also breaks an ICMP receive when its handler has
  SA_RESTART, so the return-to-user path can enter BusyBox's timeout handler.
  A returning SA_RESTART alarm handler leaves this ICMP receive with EINTR;
  automatic syscall restart in that case is not implemented.

The raw transport is necessary in addition to `icmp::Socket`: smoltcp's ICMP
endpoint can match an identifier or errors quoting a TCP/UDP port, but cannot
wildcard every identifier/type. Its receive result also lacks destination and
TTL. smoltcp's raw socket synthesizes a 20-byte IPv4 header from the received
representation, retaining source/destination, protocol, length and TTL. It
normalizes fields not in that representation (IP ID, flags, options, TOS).
Its raw ingress hook runs before the local-destination check, so Akuma checks
assigned destination addresses before returning packets to userspace.

The smoltcp automatic echo-reply arm runs after ICMP socket delivery and is
not suppressed by a bound ICMP endpoint. Host tests verify that a socket
receives the reply to its own loopback request, alongside raw listeners.
The existing `incoming_ping_is_answered_without_an_icmp_socket` test remains.

## BusyBox -W and caught alarms

The first focused guest probe passed loopback ping and the proc/route readers,
but an unanswered `ping -c1 -W2 10.0.2.99` stayed blocked. Its black-box syscall
trace showed SO_BROADCAST and SO_RCVBUF, a SIGALRM handler and setitimer(ITIMER_REAL),
then a receive that never returned. The existing timer IRQ did pend SIGALRM;
Akuma's generic blocking predicate intentionally suppresses EINTR for handlers
with SA_RESTART. That is a pinned policy used by TCP/UDP heartbeat users, but it
also prevents a handler that intends to exit from running during an endless wait.

ICMP receive now passes a narrow extra interrupt predicate from syscall glue to
the same yarn wait body. It checks the current thread's pending SIGALRM, mask,
and registered user handler, without consuming signal state. Caught, unmasked
alarms reach return-to-user even with SA_RESTART. The additional check excludes masked/ignored alarms. TCP/UDP keep their existing predicate. The bit/mask/handler
policy has a host test in akuma-syscalls-net; the socket-table integration test
covers the extra interrupt source while the ordinary interrupt flag is false.
This avoids a second wait loop or a global change to timer/SA_RESTART policy.

## Proc formats

`/proc/net/route` has Linux's header and tab-separated default/connected-subnet
rows for eth0. Default routes come from the actual route table; connected
subnets come from assigned interface CIDRs. Addresses and masks use Linux's
little-endian hexadecimal representation on these little-endian kernels.
Absent addresses/routes produce no fabricated rows. Metrics and usage counters
are zero. This is the input for BusyBox `route -n` and `netstat -rn`.

`/proc/net/arp` has the Linux header and no rows. smoltcp 0.14's neighbor cache
is private (`InterfaceInner::neighbor_cache`, internal `iface::neighbor`), with
no public iterator or lookup for callers. No unsafe access, upstream patch or
shadow cache was added. Available facts are interface IP/prefix/MAC and the
default gateway IP; these do not establish an IP/MAC neighbor mapping. The
shared format also has a tested complete-Ethernet-row writer for a future
public upstream cache API. An empty file does **not** prove an empty cache.

`/proc/net/dhcp` begins with `# Akuma-specific DHCP state; no Linux equivalent`.
Its key=value fields are enabled, state, address (CIDR), router, comma-separated
dns, server, server_identifier, lease_seconds, obtained_uptime_us, starts,
leases, deconfigurations and last_event_us. `none` means absent; an unavailable
lease duration is `unknown`. The server fields are smoltcp's server address
and server identifier, which can differ with relays. A fixed DHCP ACK buffer
makes the packet's advertised lease duration available; this is the advertised
duration, not remaining time. Obtained uptime is refreshed on each configured
event, including renewal. Deconfiguration clears lease facts and keeps counters.
The Configured handler previously added a route only when the ACK supplied a
router, leaving an earlier static or leased gateway active when a later ACK
omitted it. A new ACK now replaces that route even when it supplies no router.
The file reports DHCP leases, not static fallback settings. `wifi debug` reads
it verbatim and therefore requires no CLI change.

## Allocation and bounds

Each socket uses the existing smoltcp SocketSet and kernel socket-table slot.
As with UDP, creating a socket allocates two metadata vectors and two payload
vectors whose lifetimes cover the socket. RX and TX each have eight packet
slots and 12,288 bytes; exhaustion drops RX packets or returns EAGAIN on TX.
The table's existing maximum socket count bounds aggregate memory. Allocation
failure behavior follows the pre-existing UDP allocation pattern. A failed
kernel-table insertion removes the smoltcp socket; close releases its slot and
buffers. There is no allocation on the new packet send/receive/ready paths:
send scratch is 1,536 stack bytes; raw header scratch is 20 bytes. The existing
syscall bounce buffer remains the user-copy mechanism.

A single 1,500-byte static TakeOnce buffer captures DHCP ACKs; lease/DNS facts
are fixed-size state under NETWORK. Proc read_at formats into an existing
2,048-byte StackWriter and copies only the requested slice. read_file's one
Vec copy is required by the Filesystem trait and occurs after rendering.
No new unsafe or console printing is introduced; forbid attributes remain.

## Linux divergences and open work

IPv6, IP_HDRINCL, multicast, timestamp ancillary data and fragmentation are
unsupported. ICMP sends above 1,480 bytes return EMSGSIZE. Ping bind source
selection follows smoltcp's interface source selection rather than forcing a
particular assigned source on each route. Identifiers are globally exclusive
for ping sockets, even for distinct bind addresses; TCP/UDP ports are separate.
Ping errors are not delivered through MSG_ERRQUEUE. Raw packets addressed to
unassigned/broadcast destinations are filtered; this is not promiscuous capture.
An ICMP request at the head of a ping queue can produce advisory readability
before recv discards it; callers must still handle EAGAIN after readiness.
A caught SA_RESTART alarm handler that returns leaves ICMP receive with EINTR,
rather than automatically restarting it. Send queue exhaustion returns EAGAIN.
Generic existing recvmsg flag/ancillary
limitations and proc's per-read rendering rather than per-open snapshots remain.
ARP enumeration needs a public upstream API or a separate reviewed design.

## Provenance and verification

Read the repository rulebook and `SMOLTCP_0_14_UPGRADE.md` first. Sources used:
this repository; locally cached smoltcp 0.14.0 (manifest license: 0BSD), notably
socket/{icmp,raw,dhcpv4}.rs, iface/interface/{mod,ipv4}.rs, iface/route.rs,
wire/{ip,dhcpv4}.rs and public wire exports; and documented Linux socket(7),
ip(7), icmp(7), raw(7) ABI knowledge. No network or GPL/LGPL source was read.
No Linux, BusyBox, iputils or libc implementation source was consulted.
Running installed BusyBox is black-box testing, not a source dependency.

Host tests cover checksum/id rewriting, raw IPv4 synthesis, automatic echo
without sockets, automatic echo with bound sockets, replies to multiple IDs,
raw ICMP errors and TTL, identifier collisions, real Akuma loopback socket
send/receive, timeout/EINTR, route/ARP/DHCP formats and proc tree discovery.
The real socket-table integration test passed. Sandbox ptrace policy rejected
strace, and the installed host BusyBox cannot open raw sockets, so its runtime
socket-option sequence could not be traced there. The guest kernel syscall trace
provided the black-box observation instead: this BusyBox uses raw ICMP,
SO_BROADCAST, SO_RCVBUF and setitimer, and reads IPv4-prefixed replies. Full build, test, safety and
boot results are recorded in the companion `net-out/report.md` and summarized below. Hardware Wi-Fi ping and DHCP renewal/rejoin still need
validation on yoga7; no hardware performance claim is made.

## Focused amd64 QEMU result

The final no-tests kernel booted under QEMU microvm/TCG with a private copy of
an offline BusyBox root image. QEMU user networking was restricted, with no
host port forwarding. The probe completed in 28.2 host seconds; kernel syscall
tracing was enabled, so its displayed ping timing is not a performance result.

- `busybox ping -c1 -W2 127.0.0.1`: one reply, TTL 64, zero loss, exit 0.
- Reads of all three proc files succeeded. DHCP reported enabled/configured,
  10.0.2.15/24, server and identifier 10.0.2.2, advertised lease 86400 seconds,
  obtained uptime and lifecycle counters. Restricted QEMU supplied no router
  or DNS; the file reported that absence and the route file had no stale
  static default gateway.
- `busybox route -n` and `busybox netstat -rn` both parsed the connected
  10.0.2.0/24 eth0 route correctly.
- `busybox ping -c1 -W2 10.0.2.99`: no reply; receive returned EINTR after
  the armed timer, BusyBox's handler printed 100% loss, and it exited 1.
  The script then printed its completion marker.

An earlier full-self-test image did not reach init within 240 seconds under
TCG (repeated faults in an unrelated signal probe); this is not a green full
boot gate. Two initial snapshot attempts failed because QEMU tried to create
its overlay under read-only /var/tmp. Subsequent boots used disposable copies
rather than changing any existing VM or original disk. Host ptrace was blocked;
all BusyBox observations above come from running its binary and the repository's
own syscall tracer. The first focused boot exposed the SA_RESTART alarm issue;
its loopback/proc checks passed, but its unanswered ping did not complete. The
final focused boot verifies the corrective predicate.

## Final offline gates

Both requested final-source release builds pass: amd64
`headless,mt7925` and the default `cargo build --release` AArch64 build.
`CARGO_NET_OFFLINE=true scripts/premerge_build.sh --fast` was rerun after the
alarm correction and disk cleanup: **9 passed, 0 failed**, in 1047 seconds.
It covers Akuma AArch64, amd64 headless and Ryzen; Taoxichuan and Shanghai on
both architectures; and Denver's JVM profiles on both architectures. The
initial matrix had 8 passes and a disk-full/SIGBUS Ryzen failure; its logs are
preserved alongside the successful final run.

Host tests and clippy pass for all ten touched libraries: akuma-primitives,
akuma-syscalls-net, akuma-procfs, akuma-net, akuma-net-nic,
akuma-syscalls-glue, akuma-vfs-glue, akuma-kernel-core,
akuma-kernel-tests-aarch64 and akuma-svm-amd64. akuma-net has 64 unit tests
plus its real socket-table integration test; akuma-syscalls-net has 20 tests.
Some kernel library default host configurations intentionally have no tests;
their native implementations are covered by the release builds. The root
package's host test command skips its binary tests, while its host clippy
command fails in unchanged build.rs:26 because Linux-host builds do not supply
bare-metal linker metadata. This existing limitation remains reported.

The unsafe-budget gate passes at 334 production sites with every forbid
retained; no budget file changed. The bug-list recount passes for all 15
categories and totals: 1781 fixes, 543 contributing doc sections, including
six bullets for this archive record. The branch sweep used origin/main (no
local main ref); its merge base is HEAD, with no committed branch changes.
All cargo commands ran offline. Exact commands, exit codes, timings, transient
failures and logs are in the companion report. No commit or push was made.

## On the metal (2026-12-12, yoga7, after review)

The ryzen/yoga7 release profile (`--features no-tests,vfat,ext4,sound`, 27.1 MB) booted on yoga7
(MT7925, channel 56, −51 dBm), with BusyBox from the yoga image:

- `ping -c3 1.1.1.1`: 3/3, 51.6–52.4 ms, TTL 55, exit 0. `ping 127.0.0.1`: 2/2. `ping` by name
  (`dl-cdn.alpinelinux.org`): 2/2. `ping -c50 -i0.2` to the router: 50/50, 2.3–6.4 ms.
- `ping -c2 -W2` to an absent host: 100% loss, exit 1, returned after 3.0 s.
- Pings *to* yoga from the workstation: 4/4 (the automatic reply still answers with ICMP sockets
  compiled in).
- `route -n`: the default route via 192.168.1.1 and the connected 192.168.1.0/24, both on
  `eth0` — yoga's interface is `wlan0`, an open item (`proposals/FUTURE_WORK.md` Y8).
- `/proc/net/dhcp`: configured, 192.168.1.183/24, router and DNS 192.168.1.1, lease 43200 s.
- `/proc/net/arp`: header only, as designed above.
