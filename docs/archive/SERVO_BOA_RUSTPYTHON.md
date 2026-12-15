# live.akuma.sh with RustPython, in Servo on Boa

2026-12-15. live.akuma.sh's "06 / run python" example ran **RustPython** in place of MicroPython, in our Servo build
that uses **Boa** in place of SpiderMonkey. Every layer that runs the example is Rust except the guest's C library
(musl, BusyBox) and the CPU emulator (kwemu, Zig):

| Layer | What | Language |
|---|---|---|
| Browser | Servo | Rust |
| JavaScript engine | Boa, through `mozjs_boa` | Rust |
| WebAssembly | `boa_webassembly` on wasmtime | Rust |
| CPU emulator | kwemu, compiled to WebAssembly | Zig |
| Guest kernel | Akuma, `akuma-kernel-wasm` | Rust |
| Guest userspace | Alpine (musl, BusyBox) | C |
| Python | RustPython 0.6.1 (`d0276b0`), static aarch64 musl | Rust |

The page's own write-up (`bootstrap/public/akuma-kernel-wasm/`, branch `wasm-port-timeline`) says "MicroPython can
probably be replaced with RustPython. Firefox can be potentially replaced with Servo"; this is that experiment.

## Building RustPython for the guest

RustPython (MIT) from `github.com/RustPython/RustPython` at `d0276b0`, for `aarch64-unknown-linux-musl`, with no C
compiler for the target on the workstation:

```sh
CC_aarch64_unknown_linux_musl=clang CFLAGS_aarch64_unknown_linux_musl=--target=aarch64-linux-musl \
AR_aarch64_unknown_linux_musl=<rustlib>/bin/llvm-ar \
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=<dir>/ld.lld \
RUSTFLAGS="-C link-self-contained=yes -C target-feature=+crt-static" \
CARGO_PROFILE_RELEASE_OPT_LEVEL=z CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 \
CARGO_PROFILE_RELEASE_PANIC=abort CARGO_PROFILE_RELEASE_STRIP=true \
cargo build --release --target aarch64-unknown-linux-musl --no-default-features \
    --features threading,stdio,importlib,host_env
```

- `psm` (stack growth) assembles one file: clang with `--target` does it.
- The linker asks for `-ldl -lm`, which musl keeps inside `libc.a`: `ld.lld` is a two-line wrapper running
  `rust-lld -flavor gnu "$@" -L <stubs>`, `<stubs>` holding empty `libdl.a`/`libm.a`. Naming it `ld.lld` makes rustc
  pass lld-style arguments; changing `RUSTFLAGS` instead would rebuild every crate.
- **Size is the constraint.** The wasm kernel takes a root archive of at most 48 MiB (`ROOTFS_MAX`,
  `crates/akuma-kernel-wasm-core/src/rootfs.rs`) and the served root is 35 MB. The default build with the frozen
  standard library is 56 MB stripped; with built-in modules only and the size profile above it is **9.7 MB**.
- **Running a file needs `importlib.machinery`** (`set_main_loader`); `-c` does not. Its four source files
  (`__init__`, `_bootstrap`, `_bootstrap_external`, `machinery`, 136 KB) go in `/usr/local/lib/python3.15t/importlib/`,
  RustPython's default path, so no environment variable is needed.

The root was the served `rootfs.tar` with `usr/bin/rustpython` and that directory appended (45.3 MB). The example
became `printf 'import sys\nprint(sys.version)\n' > demo.py && uname -a && rustpython demo.py` (the original
`demo.py`, `uname -a` added, `rustpython` for `micropython`).

## Results

| Where | Result |
|---|---|
| Node (`run-node.mjs --net none`) | `Akuma akuma 0.0.10 098e8fb6 aarch64 Linux`, then `3.15.0.alpha (heads/main:d0276b0, Dec 14 2026, 19:15:46)` / `[RustPython 0.6.1 with rustc 1.100.1 (20ddd0171 2026-11-25)]`; 43 s for the whole run |
| Servo on Boa, Linux workstation, headless, the page served locally | the same output in the page's terminal, the example clicked by a harness at the prompt |
| Servo on Boa, Akuma on the yoga7 | the same output, from https://live.akuma.sh/ itself: the site served the RustPython root and page for this run only (10:40-10:45, its sync timer stopped, both files restored by md5 afterwards). Akuma `6.6.6-akuma-0.0.10 1bf37a6f` x86_64, GRUB entry 9 (12 cores), the `medium` servoshell under `/bin/kiosk`, the example clicked through `KIOSK_CTL`. The prompt was up within 45 s of starting Servo and the output within 25 s of the click |

![Servo on Boa on Akuma (yoga7) running RustPython in live.akuma.sh](images/servo-boa-rustpython-yoga7.png)

## Open

- RustPython is not in the served root: the 48 MiB cap leaves 13 MB, and a RustPython with a usable standard library
  (`os`, `json`, ...) needs more. Raising `ROOTFS_MAX`, or a root without TinyCC's static libraries, would make room.
- The Linux harness took its screenshot before the shell drew its next prompt; the yoga7 one is after it.

## Background

`docs/archive/SERVO_ON_BOA_AKUMA.md` (Servo on Boa booting live.akuma.sh), `docs/archive/SERVO_KIOSK_YOGA7.md`.
