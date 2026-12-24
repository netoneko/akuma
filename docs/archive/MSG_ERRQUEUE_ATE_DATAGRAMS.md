# `MSG_ERRQUEUE` ate datagrams, and a zero-length `send` sent a byte (2026-12-23)

Two Linux ABI bugs in `akuma-syscalls-glue`'s inet socket paths, used by both the AArch64 and amd64
kernels. Found because QEMU's user network (libslirp) under QEMU's `-accel kvm` on the yoga7 could not
resolve a name or carry a TCP stream for its OpenBSD guest (`QEMU_KVM_ACCEL.md` § 7).

## Symptom

OpenBSD booting under QEMU on Akuma's `/dev/kvm` spent minutes in rc's library relink. Each relinked
`smtpd-*` binary's `install.sh` runs `./smtpd-ca -V`, which resolves the host's own name through
slirp's DNS at 10.0.2.3, and every query timed out (5 s, retried). Once DNS worked, the guest's
`GUEST-NETCHECK` got `400 Bad Request` from `http://cdn.openbsd.org/` and a TLS handshake failure
over https. The same QEMU and image on Linux KVM pass all four checks.

## Cause 1: `MSG_ERRQUEUE` was ignored

An `LD_PRELOAD` shim on QEMU's socket calls showed QEMU sending each query to 1.1.1.1 and getting the
answer back 7 ms later, as `recvmsg(fd, ..., 0x2000) = 106`. A `-object filter-dump` on the netdev
showed slirp never sent the answers toward the guest's NIC. `0x2000` is `MSG_ERRQUEUE`. Before every
`recvfrom` on a UDP socket, libslirp (`src/socket.c`, `sorecvfrom`, BSD-3-Clause) asks for the
socket's error queue to forward ICMP errors (`IP_RECVERR`). On Linux an empty queue answers `EAGAIN`.
Akuma ignored the flag (`_flags`), so the call returned the *datagram*. slirp found no `IP_RECVERR`
control message in it and returned, so every forwarded answer was consumed and dropped.

## Cause 2: a zero-length `send` sent one byte; a zero-length `recv` read one

The same shim, with `send`/`recv` hooked, showed every TCP stream slirp opened begin with
`send(fd, p, 0, 0) = 1`. slirp sends exactly that after a non-blocking `connect`. The server then
saw one stray byte before `HEAD / HTTP/1.0` and before each TLS ClientHello.
`alloc_net_bounce(want)` gives a buffer of at least one byte (its plan floors the size at 1 so an empty
request still yields a buffer), and returned it with *length* 1. `sys_sendto` copies and sends
`kernel_buf.len()` bytes, so a zero-length send copied the byte after the caller's pointer and sent it.
Two more callers had the same exposure: the AF_UNIX send path (a zero-length datagram became a 1-byte
one), and the inet `sys_recvfrom`, where `recv(fd, p, 0, 0)` consumed one byte and wrote it to `p`.

## Fix

- `MSG_ERRQUEUE` (`net.rs`): `sys_recvfrom` and `sys_recvmsg` on an inet socket answer `EAGAIN`.
  Akuma keeps no error queue, so it is always empty.
- `alloc_net_bounce` returns a buffer whose length is `min(size, want)`. The one-byte floor is now a
  capacity only. That fixes every caller at once, and the boot self-test
  (`test_net_bounce_alloc_degradation`) asserts `alloc_net_bounce(0)` is empty.

## Verified

- `userspace/probes/amd64/slirpsock` checks all three behaviours over loopback. It passes on Linux. On
  the old kernel it failed all three: the datagram came back from the error-queue read, the peer read
  `XGE` after a zero-length send of a buffer starting `X`, and `recv(…, 0)` returned 1 and wrote `T`
  into the guard byte. On the new kernel it passes.
- The yoga7 (entry 17, QEMU `-accel kvm`): OpenBSD reaches `GUEST-NETCHECK done` 54 s after QEMU
  starts, with uname, dhcp, clock, dns, http and https all ok, as on Linux (21 s there).
- Checks run: `clippy` on both kernels and `premerge_build.sh --fast`.

## Open

- A zero-length `recv` on a TCP socket waits for data before returning 0 (it consumes nothing). Linux
  returns 0 at once. Pinned rather than fixed. Nothing is known to depend on it.
- Nothing implements `IP_RECVERR`, so a program that wants ICMP errors (slirp forwarding "port
  unreachable" to its guest) gets none.

## Background

- `QEMU_KVM_ACCEL.md` § 6 and § 7: how the slow boot was traced to these.
- `docs/reference/subsystems/networking.md` § Divergences from Linux.
