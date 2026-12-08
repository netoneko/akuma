# `sendmmsg` was missing: every glibc name lookup failed

**2026-12-08.**

## Symptom

A static glibc MicroPython 1.29 (unix port, mbedTLS) built on Linux ran on Akuma, but `socket.getaddrinfo("akuma.sh",
443)` raised `OSError: [addrinfo error -3]` (`EAI_AGAIN`) on the yoga7 and under KVM. musl programs resolved the same
name (busybox `nslookup`), and the same binary resolved on Linux inside an empty `bwrap` sandbox with only
`/etc/resolv.conf`, so static glibc's NSS was not the cause.

## Cause

`strace_err` showed six `[sc!] nr=307 -> -38`: x86_64 307 is `sendmmsg`. glibc's stub resolver sends the A and AAAA
queries with one `sendmmsg` and treats `ENOSYS` as a failed send, retrying until it gives up. Neither kernel had the
call (no `nr`, no `akuma-syscalls-abi` row, no glue arm).

## Fix

`net::sys_sendmmsg`: `sys_sendmsg` for each `struct mmsghdr`, writing each message's byte count into its `msg_len`;
`vlen` capped at `UIO_MAXIOV` (1024); an error on the first message is the call's error, a later one ends the call with
the count sent. `nr::SENDMMSG = 269`, the abi row (`Sendmmsg => SENDMMSG = 307`), amd64's dispatcher arm and a
boot-suite check that 307 hops to 269. `recvmmsg` is still absent: it needs `MSG_DONTWAIT` honoured per message
(`MSG_WAITFORONE`), which `sys_sendmsg`/`recvmsg` do not read.

**Cap (same day, follow-up commit):** `sendmmsg` is not on the BKL opt-out list (neither is `sendmsg`, whose AF_UNIX
path must stay BKL-held), so the whole call holds the BKL except while a send is parked. With Linux's 1024 entries of
64 KB that is ~64 MB of copying in one hold. The call now sends at most 64 (`SENDMMSG_PER_CALL`) and returns the short
count, which callers must already handle.

## Verified

A static probe (`sendmmsg.c`: two datagrams over UDP loopback in one call, `msg_len` per entry, both datagrams intact
and separate, `vlen` 0, `EBADF`) passes on the Linux host and on Akuma under KVM. The static MicroPython resolves and
completes HTTPS GETs to akuma.sh (26 KB) and example.com under KVM; amd64 boot suite green; aarch64 builds.

## Still open

- `recvmmsg` (x86_64 299, asm-generic 243).
