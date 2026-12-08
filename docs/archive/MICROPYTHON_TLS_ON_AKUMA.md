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

## On the live.akuma.sh kernel (wasm64 under Node), with meow.py

live.akuma.sh is Akuma's wasm64 kernel (`akuma-kernel-wasm-core`) on unkernel's kwemu, which runs **static aarch64**
programs. **Correction (same day):** an earlier version of this page said a wasm64 MicroPython would be needed; it is
not, the aarch64 build below runs as it is. Verified 2026-12-08 under Node with meow.py at `d0a83cbc` (the user is
porting meow.py by hand; nothing in it was changed):

```
3.4.0; MicroPython v1.29.0 on 2026-12-08 linux linux [Clang 21.1.0] version
... meow_test.py: Ran 16 tests  OK
GET https://example.com/ 200 577 bytes 14070 ms
```

(The same 16 tests pass under MicroPython on the Linux host. The GET goes through the `requests` meow.py uses; TLS
under the emulated CPU is slow, about 14 s for one request.)

### Build: static aarch64 MicroPython with zig

Zig 0.16 (the one unkernel vendors, `vendor/toolchain/zig-dl/`) as the cross compiler, through wrapper scripts named
`aarch64-zig-{gcc,ar,strip,size}` on `PATH` (kept in the session scratchpad; recreate them from this list):

- `gcc`: `zig cc -target aarch64-linux-musl "$@"`, except that MicroPython's qstr step preprocesses **many sources in
  one `-E` call** and one step feeds the preprocessor **stdin** (`-`), and in both cases `zig cc` falls back to the
  host's `/usr/include` (`bits/libc-header-start.h` not found). The wrapper (Python) runs each source, and stdin
  through a temporary `.c` file, separately; it also drops `-Wl,-Map=...,--cref`, which zig's linker lacks.
- `ar`: `zig ar`. `strip` and `size`: no-ops (`zig objcopy --strip-all` reports "unimplemented"), so the binary is
  unstripped, 3.4 MB.

```sh
make -j16 -C ports/unix CROSS_COMPILE=aarch64-zig- BUILD=build-aarch64 PROG=micropython-aarch64 \
    MICROPY_PY_FFI=0 MICROPY_PY_BTREE=0 LDFLAGS_EXTRA=-static
```

`MICROPY_PY_BTREE=0`: berkeley-db includes `sys/cdefs.h`, which musl does not ship; meow.py does not use `btree`.

### The disk

live.akuma.sh's own `scripts/mkrootfs.sh` with `bash` added (meow.py's Bash tool runs `/usr/bin/env bash`; the
published image has only BusyBox `sh`), then appended (`tar -r --owner=0 --group=0`):

| path | what |
|---|---|
| `/usr/bin/micropython` | the aarch64 build above |
| `/root/meow/{meow.py,meow_test.py}` | meow.py `d0a83cbc` |
| `/root/meow/https_check.py` | one `requests.get("https://example.com/")` |
| `/root/.micropython/lib/{requests,unittest}` | `mip.install(..., mpy=False)` run on the host; MicroPython's default path |

26.8 MB (the published `rootfs.tar` is 18.7 MB). Run with a site directory holding it as `rootfs.tar`:

```sh
node run-node.mjs --site SITE --sh 'cd /root/meow && micropython meow_test.py; micropython https_check.py'
```

### Kernel fix: `posix_spawn` (`os.system`) was `ENOSYS`

On the published kernel (`2633ec1f`) 13 of the 16 tests passed: every Bash-tool test raised `OSError: 38` from
`os.system`. musl's `system()` is `posix_spawn`, whose child is `clone(CLONE_VM | CLONE_VFORK | SIGCHLD, stack)`; the
wasm kernel accepted only `clone(SIGCHLD)` (`[akuma] clone flags 0x4111 are not supported (fork only)`).
`akuma_syscalls_proc::clone::decode` already names that case `SpawnFork` and says how the other kernels serve it; the
wasm kernel had its own flag test instead of the crate's. Its `fork` now asks `decode` and serves `Fork` and
`SpawnFork` (exit signal `SIGCHLD`) with its eager copy entering on the given stack. The parent is not suspended:
musl's parent blocks on a close-on-exec pipe until the child execs. Threads stay `ENOSYS`. Host test
`tests/spawn_clone.rs` (the child runs on its stack; a thread clone is `ENOSYS`). The kernel was rebuilt with
`unkernel/poc/akuma/build.sh --akuma <this checkout> build` into a scratch `OUT`; `public/` was not touched.

### meow.py end to end (a real model call)

With a z.ai key in `OPENAI_API_KEY` and the prompt "Run uname -a with the Bash tool and tell me what kernel this is,
in one sentence." on stdin:

- **amd64 Akuma under KVM** (`801f6517`, the x86_64 static MicroPython, `apk add bash`): works in 7.3 s. meow.py
  called the Bash tool (`uname -a` -> `Akuma akuma 0.0.9 801f6517-release-smp-shared x86_64 Linux`, exit 0) and
  answered "This is the **Akuma** kernel, version 0.0.9 ...".
- **The wasm kernel under Node**: at first `OSError: [Errno 11] EAGAIN` at meow.py line 250,
  `_thread.start_new_thread`: meow.py runs `Meow.tick` on a second thread and the wasm kernel had no threads (the
  test suite never starts one, which is why it passed). The kernel gained threads and real futexes the same day
  (wasm.md § Threads; host test `tests/threads.rs`). Then, same prompt: **works in 27 s** -
  `executing bash with arguments {'command': 'uname -a'}`, `Akuma akuma 0.0.9 e4d56350-release-wasm64 aarch64
  Linux`, exit 0, and the model's one-sentence answer. A MicroPython check with four `_thread` workers, a lock and
  `gc.collect()` (its GC signals each thread with `SIGUSR1` through `tgkill`) also passes, and so do the 16 tests
  and unkernel's `poc/akuma/build.sh test`.

### Size

| | tar | gzip -9 |
|---|---|---|
| published `rootfs.tar` | 18.7 MB | 8.9 MB |
| with MicroPython, bash and meow.py | 26.8 MB | 10.9 MB |

The 8.1 MB added: MicroPython 3.4 MB (unstripped: no aarch64 strip on this host), bash with readline, ncurses and
terminfo 4.4 MB, meow.py and the two `mip` libraries 43 KB.

### For the recording

- Needs a live.akuma.sh rebuild from a commit with the `posix_spawn` fix and threads (`./build.sh kernel`), and a rootfs with
  `bash`, MicroPython and the two `mip` libraries (`PACKAGES=bash ./build.sh rootfs`, then append the files above).
- meow.py proper needs `OPENAI_API_KEY` and makes real API calls (run here with a z.ai key from the environment, never
  printed). The user plans a `/bin/sh` fallback when `bash` is absent, which would drop bash's 4.4 MB.
- In the browser the guest's TCP goes through the page's relay (`config.json` `proxy`); under Node it is this
  machine's own sockets.

## Still open

- **The on-Akuma build** of the unix port: `gcc` processes get stuck, and the script avoids SysV semaphores and
  caps `make -j` at 2 (FUTURE_WORK B1). Python's `multiprocessing` semaphores live in `/dev/shm`, which exists on
  every Akuma kernel since `428a75ba`; the semaphore workaround may no longer be needed.
- `recvmmsg` is still absent.

## Background

[SENDMMSG_MISSING](SENDMMSG_MISSING.md), [MEMFD_FTRUNCATE_SPARSE](MEMFD_FTRUNCATE_SPARSE.md) (`/dev/shm`),
[`docs/reference/subsystems/wasm.md`](../reference/subsystems/wasm.md) (the wasm kernel),
github.com/netoneko/meow.py `scripts/build-micropython.sh`.
