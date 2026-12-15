# Nesting Rust runtimes — additional experiments

December 14, 2026. The guest was Akuma 0.0.10 at `098e8fb6`, running AArch64 Linux userspace on kwemu inside the wasm64 kernel. The local kernel test used Node 24.13.0. The browser tests used the public [live.akuma.sh](https://live.akuma.sh/) deployment.

## RustPython in the AArch64 guest

Built [RustPython 0.6.1 at `a201d773`](https://github.com/RustPython/RustPython/tree/a201d77350a1e29939f1a5d0358690d01bd845da) for `aarch64-unknown-linux-musl` with Rust 1.100.1 and Zig 0.15.2 for C dependencies. Both builds used the upstream `wasm-release` profile with size optimization set to `z`, fat LTO, one codegen unit, panic abort, and symbol stripping. The smallest variants also omit native unwind tables.

| Static AArch64 ELF | Bytes | MiB | gzip `-9n` |
| --- | ---: | ---: | ---: |
| RustPython core CLI, with native unwind tables | 9,132,728 | 8.71 | 4.34 MiB |
| RustPython core CLI, unwind tables removed | 7,887,392 | 7.52 | 3.99 MiB |
| RustPython with Meow's modules, with native unwind tables | 17,650,072 | 16.83 | 8.40 MiB |
| RustPython with Meow's modules, unwind tables removed | 15,356,160 | 14.64 | 7.76 MiB |
| MicroPython from the live site's rootfs, after symbol stripping | 771,808 | 0.74 | 0.40 MiB |

The core build used `--no-default-features --features stdio`. It printed `42` with `-S -c 'print(6 * 7)'` under both QEMU user mode and the Node WASM kernel. The Meow build used `stdio,stdlib,importlib,threading,ssl-openssl-vendor,ucd_3_2_0`. Requests brings in IDNA through the Python standard library and needs the Unicode 3.2 tables. The binary sizes exclude the guest's Python `Lib/` tree, Requests and its dependencies, and Bash. The test rootfs held the 14.64 MiB ELF and those runtime files in a 39,178,240-byte tar.

All 22 tests from [Meow at `1921ad50`](https://github.com/netoneko/meow.py/tree/1921ad502db8fa97d411ee790d991fe6da75b385) passed on the 14.64 MiB build. The tests mock the transport and cover the shell tool. Node took 37.2 seconds wall time, including guest startup and imports. The test runner reported 0.73 seconds for the tests themselves. The MicroPython control also passed all 22 tests on the same kernel.

The unmodified Meow CLI completed a two-request exchange in 38.9 seconds with a local HTTPS test server. The worker thread received a tool call, ran `uname -a` through Bash, submitted the result, and exited successfully. The harness redirected the endpoint and used a certificate with a subject alternative name for the guest-visible address `10.0.2.2`. It kept certificate verification enabled. The successful run used Requests' default blocking sockets and exercised a scripted API response.

Two compatibility adjustments were needed. `OPENSSL_armcap=0` skipped OpenSSL's CPU probes after kwemu trapped on `sm3partw1`. The OpenSSL backend also omitted the `_ssl.HOSTFLAG_NEVER_CHECK_SUBJECT` export despite implementing `_host_flags`. Without the export, Requests' TLS setup raised an `AttributeError` when setting `hostname_checks_common_name`. The harness supplied the missing constant so the existing setter could configure OpenSSL. A separate timed-socket TLS probe stalled after reading an empty pipe created with `O_NONBLOCK`. The tested kernel's `pipe2` path only applied `O_CLOEXEC`.

Local artifacts from the experiment are in `target/rustpython-meow/`. The stripped binaries are `rustpython-minimal-no-unwind` and `rustpython-meow-no-unwind`. The build command is in `build-rustpython.sh`, and the test commands are in `run-checks.sh`. The Meow results are in `rustpython-trimmed-suite.log` and `rustpython-blocking-https.log`.

## Official Servo nightly

The [official Linux x64 download](https://servo.org/download/) passed its published SHA-256 check and reported Servo `0.9.0-4f6d8c08f`. WebDriver opened the live page and passed `uname -a; sleep 1; exit 37` through the page's shell-input query parameter. The guest printed `Akuma akuma 0.0.10 098e8fb6 aarch64 Linux`, and the page reported `exited (37)`. Both the default configuration and `--enable-experimental-web-platform-features` passed.

The local copy can open the demo in a desktop window from the Akuma checkout.

```sh
./target/servo-akuma/servo/servoshell https://live.akuma.sh/
```

The WebDriver results and screenshots are in `target/servo-akuma/` as `verified-default.json`, `verified-experimental.json`, `default.png`, and `experimental.png`.

The official `servoshell` binary tested here is a dynamically linked Linux desktop application. Adding it to an Akuma image is a future packaging test.
