# Akuma wasm64 crate reuse

2026-11-26. The wasm kernel dropped from 4,894 to 4,076 physical Rust lines.
`scripts/cloc_akuma.py` counted 3,987 code lines before and 3,274 after.
The largest change moved the filesystem into a separately licensed crate.
Including the new crate's 584 code lines, the two source directories contain
3,858 code lines together.

## Root filesystem

`akuma-rootfs` is BSD-2-Clause and forbids unsafe code. It owns the ustar
reader, inode table, byte-oriented path traversal, directory enumeration, and
file data operations. Its frame interface takes `PhysAddr`. The wasm kernel
supplies its existing frame allocator and byte accessors and keeps the host
buffer and syscall user copies. The archive fits in the existing 48 MiB buffer.
Unmodified archive files still support borrowed reads, and writes use guest
frames. `akuma-vfs::dev` supplies the names and modes for the existing devices.
The wasm adapter adds the `console` alias and dispatches their I/O.

`akuma-ext2` passed the wasm64 build and all 145 host tests against RAM-backed
fixtures. Its `BlockDevice` reads into caller-owned buffers. The ext2 read path
allocates a block map and cache buffers, and its public path operations take
UTF-8 strings. The wasm filesystem accepts byte paths and loads untouched ELFs
directly from the archive. Preserving those properties with ext2 would require
new interfaces and filesystem work. The ustar boot format therefore remains
in use. `akuma-vfs::MemoryFilesystem` also needs to own every file's bytes, and
the curl archive alone is about 20 MB against the 8 MiB kernel heap.

The first extraction initialized the archive field with an empty slice. Its
nonzero pointer caused the 1.7 MB inode table to be emitted in the wasm data
section as part of the same static. Initializing that field with `None` kept the
table zero-initialized and brought the release module back to about 491 KB.

## Process runtime

`akuma-syscalls-proc` supplies wait status and exec argument accounting. The
argument buffer remains 64 KiB with 256 strings and keeps the same payload
capacity. The kernel still accepts only plain `clone(SIGCHLD)`, including its
optional child stack. The shared clone decoder classifies thread and
shared-address-space requests, so this port still needs its own acceptance
check. Child selection and waits use the kwemu process table. The native
`akuma-slot-table` stores heap-owned processes and tracks concurrent retirement.
The wasm table keeps its 16 process slots in static storage.

A wasm64 check of `akuma-exec --no-default-features` fails in `akuma-switch`
because `akuma-exec-core::thread::Context` is defined only on AArch64 and x86_64.
A wasm implementation must also account for suspension. The wasm kernel returns
to the host when blocked and rewinds the guest syscall instruction. The native
scheduler parks inside the syscall on a saved kernel stack. Reusing it requires
host-supported continuations or a change to the blocking interfaces, along
with a guest MMU and user-access backend. The current event loop and address
space remain local. [Wasm kernel reference](../reference/subsystems/wasm.md)

## Other reuse

| Crate | Use |
| --- | --- |
| `akuma-affinity` | Report the default mask for the one online CPU. |
| `akuma-primitives` | Share the positive Linux errno table and encode errors at the syscall boundary. |
| `akuma-syscalls-linux` | Reuse open, descriptor and mapping flags, `PollFd`, `IoVec` and `MsgHdr`. |
| `akuma-pod` | Copy those wire values, descriptor sets and pipe descriptor pairs using byte views. |

The signal registration syscalls are stubs. Wiring `akuma-syscalls-signal` would
add per-process state, guest copies, and delivery behavior. Wiring `akuma-tty`
would add terminal responses and require a host input path for console stdin.
Both are separate feature changes. The AF_INET table stays with the kwemu
host bridge, since `akuma-net` couples its socket state to smoltcp.

## Verification

The final build passed wasm64 Clippy, all 15 Chrome guests, both live HTTP
requests in Node v26, and a shell redirect to `/dev/null`. The APK demo
installed `ca-certificates-bundle`. The address, user-pointer, unsafe, copy,
and mutation ratchets passed. The
unsafe count in the wasm kernel stayed at 24 sites. The mutation budget assigns
302 occurrences to the kernel and 54 to the extracted filesystem. The previous
kernel allowance was 349.

From the Akuma checkout, use the existing PoC Cargo target directory.

```sh
CARGO_TARGET_DIR=../unkernel/vendor/build/akuma-poc/cargo \
  cargo clippy -Zbuild-std=core,alloc --target wasm64-unknown-unknown \
  -p akuma-kernel-wasm -- -D warnings
```

From the unkernel checkout, `poc/akuma/build.sh test` must report 15 passing
guests. From its `poc/akuma` directory, run the live network check with Node v26.

```sh
/usr/local/bin/node ./run-node.mjs --rootfs rootfs-curl.tar --sh \
  'curl -sI https://example.com | head -1; curl -sI http://example.com | head -1; echo hidden >/dev/null; echo redirect-ok'
```

Expect `HTTP/2 200`, `HTTP/1.1 200 OK`, and `redirect-ok`. The HTTPS request
occasionally timed out or closed after TLS negotiation in baseline and
checkpoint runs. In a timing trace, the peer closed about 14 seconds after its
first TLS response. The guest sent its next flight about 3 seconds after the
close. A control with the process-only checkpoint and the same curl archive
also reproduced the TLS EOF. The HTTP and redirection portions can still pass
in a run where HTTPS fails, so each output line is checked independently. The network
check passed on every staged build when run serially after the Chrome tests.
