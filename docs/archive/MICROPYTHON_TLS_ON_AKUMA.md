# MicroPython 1.29 with TLS on Akuma (2026-12-08)

For the meow.py port (github.com/netoneko/meow.py) and a prerecorded demonstration on live.akuma.sh. meow.py's
`scripts/build-micropython.sh` (`631ee481`) builds MicroPython's unix port with mbedTLS; run on Akuma, the build
failed and its `gcc` processes got stuck. The user's call: build on Linux, check it runs on Akuma with TLS, and
leave the on-Akuma build for later (FUTURE_WORK B1).

## Result

A static x86_64 MicroPython built on Linux runs on Akuma (the yoga7's metal, and amd64 under KVM) and completes
HTTPS requests once Akuma has `sendmmsg` (`801f6517`, [SENDMMSG_MISSING](SENDMMSG_MISSING.md)). On the yoga7, over
its MT7925 wifi:

```
akuma.sh b'HTTP/1.1 200 OK\r\nServer: nginx/1.24.0 (U' 26040 bytes 189 ms
example.com b'HTTP/1.1 200 OK\r\nDate: Tue, 08 Dec 2026 ' 888 bytes 302 ms
modules ok b'-q\x16B' /
```

(Under KVM with QEMU's user network: 798 ms and 1120 ms.)

## Build (Linux host, glibc, gcc)

```sh
git clone --depth 1 -b v1.29.0 https://github.com/micropython/micropython.git
cd micropython
make -C ports/unix submodules        # pulls lib/mbedtls, lib/berkeley-db, ...
make -j16 -C mpy-cross
make -j16 -C ports/unix MICROPY_PY_FFI=0 LDFLAGS_EXTRA=-static
# -> ports/unix/build-standard/micropython: 2.1 MB, static, stripped
```

- `MICROPY_PY_FFI=0`: no libffi to link statically; meow.py does not use `ffi`.
- `LDFLAGS_EXTRA=-static`: the yoga7 root is Alpine (musl). A static glibc binary needs nothing from it. The link
  warns that `getaddrinfo` "requires at runtime the shared libraries from the glibc version used for linking"; it
  does not here (glibc ≥ 2.34 has the `files` and `dns` NSS modules built in). Checked by running it on Linux in
  an empty `bwrap` with only `/etc/resolv.conf`: it resolves.
- mbedTLS comes from MicroPython's own submodule (the `standard` variant has `ssl`); nothing from the host.

## Run on Akuma

Copy the binary over ssh (`cat > /tmp/mp` on the guest) and run a script. The test used here:

```python
import ssl, socket, time
for host in ("akuma.sh", "example.com"):
    t0 = time.ticks_ms()
    a = socket.getaddrinfo(host, 443)[0][-1]
    s = socket.socket(); s.connect(a)
    t = ssl.wrap_socket(s, server_hostname=host)
    t.write(b"GET / HTTP/1.0\r\nHost: " + host.encode() + b"\r\n\r\n")
    n = 0; first = None
    while True:
        b = t.read(4096)
        if not b: break
        if first is None: first = b[:40]
        n += len(b)
    t.close()
    print(host, first, n, "bytes", time.ticks_diff(time.ticks_ms(), t0), "ms")
import json, hashlib, re, os
print("modules ok", hashlib.sha256(b"x").digest()[:4], os.getcwd())
```

Note `ssl.wrap_socket` does not verify the certificate by default in MicroPython; a demonstration that claims
verification needs an `SSLContext` with `CERT_REQUIRED` and a CA bundle (`/etc/ssl/certs/ca-certificates.crt` on
the yoga7).

## What failed first

`getaddrinfo` raised `OSError: [addrinfo error -3]` (`EAI_AGAIN`) on Akuma while musl's resolver (busybox
`nslookup`) worked. `strace_err` showed x86_64 307, `sendmmsg`, answering `ENOSYS`: glibc's stub resolver sends the
A and AAAA queries in one `sendmmsg`. Akuma now has it, capped at 64 messages per call so one call's BKL hold stays
bounded (`SENDMMSG_PER_CALL`).

## For the live.akuma.sh demonstration

- live.akuma.sh is the wasm64 kernel on kwemu (`project-akuma-on-unkernel-poc`); this binary is x86_64 and does
  not run there. A recording made on the yoga7 or under KVM shows the amd64 kernel; a live run in the browser needs
  a wasm64 build of MicroPython (its unix port against the wasm kernel's libc), which nobody has tried.
- The TLS path in the wasm kernel is separate (its network is the host's, through kwemu); check `getaddrinfo` and
  `sendmmsg` there before recording.
- meow.py itself was not run in this session (the user is porting it by hand); only the interpreter, sockets, DNS, TLS, `json`, `hashlib`, `re`
  and `os`.

## Still open

- **The on-Akuma build** of the unix port: `gcc` processes get stuck, and the script avoids SysV semaphores and
  caps `make -j` at 2 (FUTURE_WORK B1). Python's `multiprocessing` semaphores live in `/dev/shm`, which exists on
  every Akuma kernel since `428a75ba`; the semaphore workaround may no longer be needed.
- `recvmmsg` is still absent.

## Background

[SENDMMSG_MISSING](SENDMMSG_MISSING.md), [MEMFD_FTRUNCATE_SPARSE](MEMFD_FTRUNCATE_SPARSE.md) (`/dev/shm`),
github.com/netoneko/meow.py `scripts/build-micropython.sh`.
